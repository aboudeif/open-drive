//! Open Drive server binary (doc 03 §1, §6 step 3.1).
//!
//! Single binary: loads [`Config`], opens the SQLite [`Db`] (running
//! embedded migrations), builds the axum router, binds host/port from
//! config, and serves with graceful shutdown. Static frontend files are
//! served by the router when the frontend has been built; the server does
//! not fail startup when they are missing (see `app.rs`).

use open_drive::app;
use open_drive::state::AppState;

use std::sync::Arc;

use anyhow::Context;
use open_drive_core::config::{Config, MAINTENANCE_INTERVAL_SECS};
use open_drive_core::db::{Db, now_epoch_ms};
use open_drive_core::jobs::{JobHandler, JobKind};
use open_drive_core::services::RequestMeta;
use open_drive_core::services::activity::{ArchiveLogHandler, enqueue_archive_log};
use open_drive_core::services::job_handlers::{
    CompressionJobHandler, ExtractTextJobHandler, JobCtx, PruneThumbnailsHandler,
    PurgeTrashHandler, ThumbnailJobHandler,
};
use open_drive_core::services::shares::expire_due_shares;
use open_drive_core::services::tus::expire_uploads;
use open_drive_core::services::versions::{GcBlobsHandler, PruneVersionsHandler};
use open_drive_core::storage::LocalBlobStore;
use serde_json::json;
use tokio::net::TcpListener;
use tracing_subscriber::EnvFilter;

/// Restrict a data directory to the server user (FL-49). A failure
/// is logged, never fatal: startup must not fail because the
/// filesystem refused a permission change on an existing directory.
#[cfg(unix)]
fn restrict_data_dir_permissions(path: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;
    if let Err(err) = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)) {
        tracing::warn!(
            path = %path.display(),
            error = %err,
            "could not restrict data directory permissions"
        );
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let config = Arc::new(Config::from_env().context("failed to load configuration")?);

    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| {
            EnvFilter::try_new(config.log_level.as_str()).unwrap_or_else(|_| EnvFilter::new("info"))
        }))
        .init();

    if config.secret_key_ephemeral {
        tracing::warn!(
            "OPEN_DRIVE_SECRET_KEY is not set: using an ephemeral secret; \
             sessions and tokens will not survive a restart. \
             Set OPEN_DRIVE_SECRET_KEY in production."
        );
    }

    // Data directories first, so a fresh checkout just works (FR-O1).
    tokio::fs::create_dir_all(&config.blob_root).await?;
    tokio::fs::create_dir_all(&config.staging_dir).await?;

    // FL-49 hardening: file bytes live on disk (blob store) and
    // metadata in SQLite — never in the database, never under a
    // web-served path. Restrict the data directories to the server
    // user (0o700, Unix only) at startup so other local users cannot
    // read blobs, staged uploads, or the database file. This is an
    // access boundary, not ransomware-proofing: only backups protect
    // against that.
    #[cfg(unix)]
    {
        restrict_data_dir_permissions(&config.blob_root);
        restrict_data_dir_permissions(&config.staging_dir);
        if let Some(path) = config
            .database_url
            .strip_prefix("sqlite://")
            .filter(|path| *path != ":memory:")
            .and_then(|path| std::path::Path::new(path).parent())
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            restrict_data_dir_permissions(path);
        }
    }

    let db = Db::connect(&config)
        .await
        .context("failed to open database and run migrations")?;
    let blobs = LocalBlobStore::new(config.blob_root.clone());
    let state = AppState::new(config.clone(), db, blobs);

    // Background-job worker: one durable queue, one handler per kind.
    // The worker loop runs forever (until shutdown); a job whose kind
    // has no handler is failed loudly by the queue, never swallowed.
    let job_ctx = JobCtx::new(state.config.clone(), state.db.clone(), state.blobs.clone());
    let handlers: Vec<Arc<dyn JobHandler>> = vec![
        Arc::new(CompressionJobHandler::new(job_ctx.clone())),
        Arc::new(ThumbnailJobHandler::new(job_ctx.clone())),
        Arc::new(ExtractTextJobHandler::new(job_ctx.clone())),
        Arc::new(PruneThumbnailsHandler::new(job_ctx.clone())),
        Arc::new(PurgeTrashHandler::new(job_ctx.clone())),
        Arc::new(PruneVersionsHandler::new(state.db.clone())),
        Arc::new(GcBlobsHandler::new(
            state.db.clone(),
            Arc::new(state.blobs.clone()),
        )),
        Arc::new(ArchiveLogHandler::new(
            state.db.clone(),
            state.config.clone(),
        )),
    ];
    let job_queue = state.jobs.clone();
    tokio::spawn(async move {
        job_queue.run_worker(handlers).await;
    });

    // Periodic maintenance, every hour (the first tick fires
    // immediately, so a restart does not wait an hour for the first
    // sweep). Each tick enqueues the durable maintenance jobs and runs
    // the two cheap sweeps directly. Every failure is logged, never a
    // panic — a missed tick is retried on the next one.
    let maintenance_queue = state.jobs.clone();
    let maintenance_db = state.db.clone();
    tokio::spawn(async move {
        let mut interval =
            tokio::time::interval(std::time::Duration::from_secs(MAINTENANCE_INTERVAL_SECS));
        loop {
            interval.tick().await;
            let now_ms = now_epoch_ms();
            if let Err(err) = enqueue_archive_log(&maintenance_queue).await {
                tracing::error!(error = %err, "maintenance: failed to enqueue archive_log");
            }
            if let Err(err) = maintenance_queue
                .enqueue(JobKind::PruneVersions, json!({}))
                .await
            {
                tracing::error!(error = %err, "maintenance: failed to enqueue prune_versions");
            }
            if let Err(err) = maintenance_queue.enqueue(JobKind::GcBlobs, json!({})).await {
                tracing::error!(error = %err, "maintenance: failed to enqueue gc_blobs");
            }
            // Phase 2 item 2.6: hourly orphan-thumbnail sweep.
            if let Err(err) = maintenance_queue
                .enqueue(JobKind::PruneThumbnails, json!({}))
                .await
            {
                tracing::error!(error = %err, "maintenance: failed to enqueue prune_thumbnails");
            }
            // FL-25 "final look": hourly purge of trashed items past
            // the retention window.
            if let Err(err) = maintenance_queue
                .enqueue(JobKind::PurgeTrash, json!({}))
                .await
            {
                tracing::error!(error = %err, "maintenance: failed to enqueue purge_trash");
            }
            match expire_uploads(&maintenance_db, now_ms).await {
                Ok(swept) => {
                    if swept > 0 {
                        tracing::info!(swept, "maintenance: expired tus uploads swept");
                    }
                }
                Err(err) => {
                    tracing::error!(error = %err, "maintenance: expire_uploads failed");
                }
            }
            if let Err(err) = expire_due_shares(&maintenance_db, &RequestMeta::default()).await {
                tracing::error!(error = %err, "maintenance: expire_due_shares failed");
            }
        }
    });

    if !state.config.frontend_dist_dir.is_dir() {
        tracing::info!(
            "frontend dist directory {:?} not found; serving the 503 \
             not-built fallback until the frontend is built",
            state.config.frontend_dist_dir
        );
    }

    let router = app::build_router(state);
    let listener = TcpListener::bind((config.host.as_str(), config.port))
        .await
        .with_context(|| format!("failed to bind {}:{}", config.host, config.port))?;
    tracing::info!(
        host = %config.host,
        port = config.port,
        public_url = %config.public_url,
        "open-drive listening"
    );

    axum::serve(listener, router)
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    Ok(())
}

/// Wait for Ctrl-C (or SIGTERM on Unix) then let axum drain in-flight
/// requests before exiting.
async fn shutdown_signal() {
    let ctrl_c = async {
        tokio::signal::ctrl_c()
            .await
            .expect("failed to install Ctrl-C handler");
    };

    #[cfg(unix)]
    let terminate = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("failed to install SIGTERM handler")
            .recv()
            .await;
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => {},
        () = terminate => {},
    }
    tracing::info!("shutdown signal received; draining in-flight requests");
}
