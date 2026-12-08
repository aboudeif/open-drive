//! Shared application state, built once at startup and cloned into
//! every handler (axum `State` is cheap to clone by design).

use std::sync::Arc;

use open_drive_core::config::Config;
use open_drive_core::db::Db;
use open_drive_core::jobs::JobQueue;
use open_drive_core::services::auth_service::RateLimiter;
use open_drive_core::storage::LocalBlobStore;

/// Everything a handler needs. Later streams extend this struct (e.g.
/// rate limiters, the tus store, the session store) — they do not create
/// parallel state.
#[derive(Debug, Clone)]
pub struct AppState {
    /// Resolved runtime configuration (the single source of defaults).
    pub config: Arc<Config>,
    /// SQLite pool handle.
    pub db: Db,
    /// Local-filesystem blob store.
    pub blobs: LocalBlobStore,
    /// Durable background-job queue.
    pub jobs: JobQueue,
    /// Shared in-memory rate limiter for the auth endpoints (FR-A4,
    /// NFR-S5). Keyed by client IP + endpoint (see
    /// `login_rate_limit_key` / `register_rate_limit_key`).
    pub auth_rate_limiter: RateLimiter,
}

impl AppState {
    /// Build state from already-initialised pieces.
    pub fn new(config: Arc<Config>, db: Db, blobs: LocalBlobStore) -> Self {
        let jobs = JobQueue::new(db.clone());
        let auth_rate_limiter = RateLimiter::new();
        Self {
            config,
            db,
            blobs,
            jobs,
            auth_rate_limiter,
        }
    }
}
