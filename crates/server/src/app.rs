//! Router construction (doc 03 §5).
//!
//! A single API mount under `/api/v1` (Phase 1, Batch 6 deleted the
//! legacy `/v1` mount — atomic cutover, no alias, decision D-01):
//! the files/auth resources are the renamed ones
//! (`routes::files::routes_api_v1`, `routes::auth_api::routes_api_v1`:
//! `/nodes`, `/folders`, `/trash`, `/me`, `GET /auth/session`, the
//! `/files/{id}/download` alias) plus the `/api/v1`-only routes
//! (`routes::api_v1`: node move/path, single activity event, own
//! shares list) and the unchanged resources at their existing paths
//! (favorites, tus, comments, activity, shares, compression, media,
//! search), layered with the [`envelope::api_envelope`] middleware,
//! which re-wraps JSON bodies in the `{data, meta}` / `{error}`
//! envelope (Phase 1 item 1.1).
//!
//! The public share-embed routes (`/s/{token}/preview`,
//! `/s/{token}/content`) live outside the prefix and are registered
//! at the top level. A request to any former `/v1…` path answers 404
//! with the standard error body (`legacy_v1_gone`), never the SPA
//! fallback. The auth middleware (permissive: it only inserts
//! `CurrentUser` when a valid credential is present) layers over the
//! whole router; dynamic per-key CORS and the app-wide security
//! headers wrap everything, including the static frontend fallback.
//! No fake/stub handlers are registered — an unimplemented route must
//! 404, never pretend to work.

use axum::Router;
use axum::http::StatusCode;
use axum::middleware::{from_fn, from_fn_with_state};
use axum::response::IntoResponse;
use axum::routing::{any, get};
use serde_json::json;
use tower_http::services::{ServeDir, ServeFile};

use crate::state::AppState;

/// Build the application router from shared state.
///
/// The single `/api/v1` mount uses the renamed files/auth routers
/// plus the unchanged modules, the `/api/v1`-only routes, and the
/// envelope middleware. Former `/v1…` paths answer 404 from
/// [`legacy_v1_gone`] instead of falling through to the SPA fallback.
pub fn build_router(state: AppState) -> Router {
    let api_v1 = Router::new()
        .merge(crate::routes::auth_api::routes_api_v1(state.clone()))
        .merge(crate::routes::files::routes_api_v1(state.clone()))
        .merge(crate::routes::favorites::routes(state.clone()))
        .merge(crate::routes::tus::routes(state.clone()))
        .merge(crate::routes::comments::routes(state.clone()))
        .merge(crate::routes::activity::routes(state.clone()))
        .merge(crate::routes::shares::routes(state.clone()))
        .merge(crate::routes::compression::routes(state.clone()))
        .merge(crate::routes::media::routes(state.clone()))
        .merge(crate::routes::notifications::routes(state.clone()))
        .merge(crate::routes::search::routes(state.clone()))
        .merge(crate::routes::api_v1::routes(state.clone()))
        .merge(crate::routes::classifications::routes(state.clone()))
        .merge(crate::routes::playlists::routes(state.clone()))
        .merge(crate::routes::account::routes(state.clone()))
        .merge(crate::routes::system::routes(state.clone()))
        // CSRF protection (Phase 1, item 1.9) layers on the `/api/v1`
        // mount. It runs after the outer auth middleware (which
        // inserts `CurrentUser`) and before the handlers.
        // Unmatched `/api/v1/*` paths answer 404 with the standard
        // error body (enveloped by the middleware below), never the
        // SPA fallback: a removed or mistyped API path must not return
        // the frontend's `index.html` or the `frontend_not_built`
        // placeholder. This is what makes the Batch 1.5 renames
        // provable — the old `/api/v1/files…` paths 404 instead of
        // falling through. The fallback is registered BEFORE the
        // layers so both middlewares wrap its response too. Layer
        // order (last added runs first): the envelope runs before
        // CSRF, so a CSRF rejection under `/api/v1` is enveloped
        // (`{error: {code: "csrf_failed", …}}`).
        .fallback(api_v1_not_found)
        .layer(from_fn_with_state(
            state.clone(),
            crate::routes::csrf::csrf_middleware,
        ))
        .layer(from_fn(crate::routes::envelope::api_envelope));
    let mut router = Router::new()
        .route("/healthz", get(healthz))
        .route("/readyz", get(readyz))
        // The legacy `/v1` prefix was removed in Phase 1, Batch 6
        // (atomic cutover, no alias). Any former `/v1…` path answers
        // 404 with the standard error body, never the SPA fallback:
        // an old client must get a machine-readable error, not
        // `index.html` (or the `frontend_not_built` placeholder when
        // the frontend is not built). CSRF does not apply here — this
        // route sits outside the `/api/v1` nest.
        .route("/v1", any(legacy_v1_gone))
        .route("/v1/{*path}", any(legacy_v1_gone))
        .nest("/api/v1", api_v1)
        .merge(crate::routes::shares::public_routes(state.clone()))
        // The auth middleware only inserts `CurrentUser` when a valid
        // credential is present and never rejects, so it can sit on the
        // whole router: `/healthz`, public share routes and the static
        // fallback are unaffected.
        .layer(from_fn_with_state(
            state.clone(),
            crate::routes::auth_api::auth_middleware,
        ))
        .with_state(state.clone());

    // Static frontend (Stream 7 builds it). ServeDir serves the built
    // files with Range + ETag support; unknown SPA paths fall back to
    // index.html. When the frontend has not been built yet the server
    // still starts and the fallback answers 503 with a
    // machine-readable code instead of failing startup.
    let dist = state.config.frontend_dist_dir.clone();
    if dist.is_dir() {
        let index = dist.join("index.html");
        let files = ServeDir::new(dist).fallback(ServeFile::new(index));
        router = router.fallback_service(files);
    } else {
        router = router.fallback(placeholder);
    }

    // Outer middleware (search-app-rs.md §2): dynamic per-key CORS,
    // then the app-wide security headers. The share-preview embed sets
    // its own CSP (`frame-ancestors *`) and is exempt from the default
    // (see `middleware.rs`).
    router
        .layer(from_fn_with_state(
            state.clone(),
            crate::middleware::dynamic_cors,
        ))
        .layer(from_fn(crate::middleware::security_headers))
}

/// Fallback for unmatched `/api/v1/*` paths: the standard 404 error
/// (see [`build_router`]).
async fn api_v1_not_found() -> open_drive_core::error::AppError {
    open_drive_core::error::AppError::NotFound
}

/// Handler for any former legacy `/v1…` path: the standard 404 error
/// (see [`build_router`]). The body is the bare standard error
/// (`{"code": "not_found", …}`) — this route sits outside the
/// `/api/v1` nest, so the envelope middleware does not apply.
async fn legacy_v1_gone() -> open_drive_core::error::AppError {
    open_drive_core::error::AppError::NotFound
}

/// Liveness endpoint: `{"status":"ok"}`. Used by the e2e smoke test and
/// by orchestrators (Docker healthcheck, Caddy).
async fn healthz() -> impl IntoResponse {
    (StatusCode::OK, axum::Json(json!({ "status": "ok" })))
}

/// Readiness is deliberately small but checks the dependency needed by
/// every authenticated product route: the database connection pool.
async fn readyz(axum::extract::State(state): axum::extract::State<AppState>) -> impl IntoResponse {
    match sqlx::query_scalar::<_, i64>("SELECT 1")
        .fetch_one(state.db.pool())
        .await
    {
        Ok(_) => (StatusCode::OK, axum::Json(json!({ "status": "ready" }))).into_response(),
        Err(_) => (
            StatusCode::SERVICE_UNAVAILABLE,
            axum::Json(json!({ "code": "unavailable" })),
        )
            .into_response(),
    }
}

/// Fallback served at every path when the frontend has not been built
/// yet. Machine-readable only (NFR-C2: no server-rendered UI copy):
/// HTTP 503 with a stable error code the frontend build can detect.
async fn placeholder() -> impl IntoResponse {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        axum::Json(json!({ "code": "frontend_not_built" })),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::Arc;

    use open_drive_core::config::Config;
    use open_drive_core::db::Db;
    use open_drive_core::storage::LocalBlobStore;
    use sqlx::SqlitePool;

    fn test_state() -> AppState {
        let mut vars = HashMap::new();
        vars.insert(
            "OPEN_DRIVE_SECRET_KEY".to_string(),
            "test-only-secret-key".to_string(),
        );
        let config = Config::from_map(&vars).expect("test config");
        // No real database is needed to build the router; the pool is
        // lazy and never used by the skeleton routes.
        let pool = SqlitePool::connect_lazy("sqlite::memory:").expect("test pool");
        AppState::new(
            Arc::new(config),
            Db::from_pool(pool),
            LocalBlobStore::new(PathBuf::from("/tmp/open-drive-test-blobs")),
        )
    }

    #[tokio::test]
    async fn healthz_returns_ok_json() {
        use axum::body::Body;
        use axum::http::Request;
        use tower::ServiceExt;

        let app = build_router(test_state());
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/healthz")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("healthz must respond");
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("read body");
        let value: serde_json::Value =
            serde_json::from_slice(&body).expect("healthz body must be JSON");
        assert_eq!(value["status"], "ok");
    }
}
