//! `GET /api/v1/search` (doc 02 FR-Q1–Q5, doc 04 §3.9).
//!
//! Thin translation layer: it extracts the authenticated caller (the
//! [`CurrentUser`] extension Stream 2's auth layer inserts — these
//! routes never parse credentials themselves), resolves pagination and
//! the search options, and calls [`search_files_with_options`]. No
//! business rule lives in this handler: the `MATCH` sanitiser, BM25
//! ranking, excerpts and SQL access scoping all live in
//! `open-drive-core`'s search service.
//!
//! Errors: `401` without the auth extension; `422` (`validation_failed`)
//! for an empty/overlong query or an invalid page token — the client
//! then restarts pagination from the first page (the `reset` semantics
//! of FR-E2). The query string is never logged (query terms are user
//! content, NFR-S6).

use axum::extract::{Query, State};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::Deserialize;
use serde::Serialize;

use open_drive_core::error::{AppError, AppResult};
use open_drive_core::services::files::{Category, get_folder_readable};
use open_drive_core::services::search::{
    SearchHit, SearchOptions, SearchScope, SearchSortKey, search_files_with_options,
};
use open_drive_core::types::{PageParams, SortOrder};

use crate::routes::rate_limit::{check_search, rate_limited_response};
use crate::state::AppState;

use super::auth::CurrentUser;

/// Build the search router. Takes the shared state for the
/// `Router<AppState>` type; handlers read state from the extractor.
pub fn routes(_state: AppState) -> Router<AppState> {
    Router::new().route("/search", get(search_handler))
}

/// Query string for `GET /api/v1/search`: the raw user query plus the
/// shared cursor-pagination parameters (FR-F8: `page_size` default 100,
/// max 1000, opaque `page_token`).
///
/// The pagination fields are inlined here, deliberately NOT
/// `#[serde(flatten)] PageParams`: `serde_urlencoded` cannot
/// deserialize a flattened struct that contains numeric fields
/// (serde#1183 — buffered values arrive as strings, so `page_size=1`
/// fails to parse as `u32` and axum rejects the request with 400
/// before the handler runs). Inlining keeps every field a direct
/// query-string key, which `serde_urlencoded` parses natively.
#[derive(Debug, Deserialize)]
pub struct SearchQuery {
    /// Raw user query; sanitised by the search service before `MATCH`.
    pub q: String,
    /// Search scope: `all` (default) or `folder` (requires
    /// `parent_id`).
    pub scope: Option<String>,
    /// The folder id for `scope=folder`; alone it also implies folder
    /// scope. `scope=all` with a `parent_id` is a validation error.
    pub parent_id: Option<String>,
    /// File category filter: `image` / `audio` / `video` / `other`.
    pub kind: Option<String>,
    /// Sort key: `relevance` (default) / `updated_at` / `name` /
    /// `created_at`. `order` is ignored for relevance (rank order is
    /// fixed: best match first).
    pub sort: Option<String>,
    /// Sort direction: `asc` / `desc` (default).
    pub order: Option<String>,
    /// Requested page size; defaults and clamps per FR-F8.
    pub page_size: Option<u32>,
    /// Opaque cursor from a previous response's `next_page_token`.
    pub page_token: Option<String>,
}

/// Response body: one page of hits plus the cursor for the next page
/// (`None` at the end).
#[derive(Debug, Serialize)]
pub struct SearchResponse {
    /// Hits in rank order (best match first).
    pub items: Vec<SearchHit>,
    /// Opaque cursor for the next page, or `None` at the end.
    pub next_page_token: Option<String>,
}

async fn search_handler(
    State(state): State<AppState>,
    user: CurrentUser,
    Query(params): Query<SearchQuery>,
) -> AppResult<Response> {
    // Search rate limit (Phase 1, item 1.10: 120/minute per user),
    // checked before any query work: a limited request costs no FTS
    // time. A limited answer is 429 with `Retry-After`.
    if let Some(retry_after) = check_search(&state, &user.id) {
        return Ok(rate_limited_response(retry_after));
    }
    let page = PageParams {
        page_size: params.page_size,
        page_token: params.page_token,
    };
    // Resolve the scope: `parent_id` alone implies folder scope;
    // `scope=all` with a `parent_id` is a contradiction.
    let scope = match (params.scope.as_deref(), params.parent_id.as_deref()) {
        (Some("folder"), Some(parent_id)) | (None, Some(parent_id)) => {
            // A grantee may search inside a folder shared with them
            // (FL-21); an unshared folder is `NotFound` here.
            let folder = get_folder_readable(&state.db, &user.as_actor(), parent_id).await?;
            if folder.is_deleted {
                return Err(AppError::NotFound);
            }
            SearchScope::Folder(parent_id.to_string())
        }
        (Some("folder"), None) => {
            return Err(AppError::validation_failed(
                "search.folder_scope_requires_parent",
            ));
        }
        (Some("all"), Some(_)) => {
            return Err(AppError::validation_failed(
                "search.parent_id_requires_folder_scope",
            ));
        }
        (Some("all"), None) | (None, None) => SearchScope::All,
        (Some(_), _) => {
            return Err(AppError::validation_failed("search.invalid_scope"));
        }
    };
    let kind = match params.kind.as_deref() {
        Some(value) => Some(Category::from_db_value(value)?),
        None => None,
    };
    let sort = match params.sort.as_deref() {
        Some(value) => SearchSortKey::parse(value)?,
        None => SearchSortKey::Relevance,
    };
    let order = match params.order.as_deref() {
        Some(value) => SortOrder::parse(value)?,
        None => SortOrder::Desc,
    };
    let options = SearchOptions {
        scope,
        kind,
        sort,
        order,
    };
    let (items, next) = search_files_with_options(
        &state.db,
        &user.as_actor(),
        &params.q,
        page.page_size(),
        options,
        page.page_token.as_deref(),
    )
    .await?;
    Ok(Json(SearchResponse {
        items,
        next_page_token: next,
    })
    .into_response())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::Arc;

    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use open_drive_core::config::Config;
    use open_drive_core::db::Db;
    use open_drive_core::storage::LocalBlobStore;
    use tower::ServiceExt;

    use super::super::auth::test_auth_middleware;

    /// Test-only state backed by a real migrated SQLite file. The
    /// database is a temp file (not `:memory:`) so the migration set —
    /// including 0013, which replaces the FTS table — runs exactly as in
    /// production.
    async fn test_state() -> (AppState, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "open-drive-search-route-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system time")
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let db_path = dir.join("test.db");
        let mut vars = HashMap::new();
        vars.insert(
            "OPEN_DRIVE_DATABASE_URL".to_string(),
            format!("sqlite://{}", db_path.display()),
        );
        vars.insert(
            "OPEN_DRIVE_SECRET_KEY".to_string(),
            "test-only-secret-key".to_string(),
        );
        let config = Arc::new(Config::from_map(&vars).expect("test config"));
        let db = Db::connect(&config).await.expect("migrations must apply");
        let state = AppState::new(
            config,
            db,
            LocalBlobStore::new(PathBuf::from("/tmp/open-drive-search-test-blobs")),
        );
        (state, dir)
    }

    /// Seed two users and one file each, with extracted content already
    /// stored (as if the extraction job ran). The FTS triggers sync the
    /// index on insert.
    async fn seed(db: &Db) {
        for (user, file, name, content) in [
            (
                "user-1",
                "file-1",
                "Quarterly report.txt",
                "revenue grew in Q1",
            ),
            (
                "user-2",
                "file-2",
                "Shopping list.txt",
                "buy apples and bread",
            ),
        ] {
            sqlx::query(
                "INSERT INTO users (id, email, password_hash, display_name, created_at, updated_at) \
                 VALUES (?, ?, 'x', 'Test', 0, 0)",
            )
            .bind(user)
            .bind(format!("{user}@example.com"))
            .execute(db.pool())
            .await
            .expect("seed user");
            sqlx::query(
                "INSERT INTO folders (id, parent_id, owner_id, name, created_at, updated_at) \
                 VALUES (?, NULL, ?, 'Drive', 0, 0)",
            )
            .bind(format!("folder-{user}"))
            .bind(user)
            .execute(db.pool())
            .await
            .expect("seed folder");
            sqlx::query(
                "INSERT INTO files (id, folder_id, owner_id, name, detected_mime, category, \
                 search_content, search_indexed, created_at, updated_at) \
                 VALUES (?, ?, ?, ?, 'text/plain', 'other', ?, 1, 1000, 1000)",
            )
            .bind(file)
            .bind(format!("folder-{user}"))
            .bind(user)
            .bind(name)
            .bind(content)
            .execute(db.pool())
            .await
            .expect("seed file");
        }
    }

    fn test_app(state: AppState) -> axum::Router {
        Router::new()
            .nest("/api/v1", routes(state.clone()))
            .layer(axum::middleware::from_fn(test_auth_middleware))
            .with_state(state)
    }

    async fn get(
        app: axum::Router,
        uri: &str,
        user: Option<&str>,
    ) -> (StatusCode, serde_json::Value) {
        let mut builder = Request::builder().uri(uri);
        if let Some(user) = user {
            builder = builder.header("x-test-user-id", user);
        }
        let response = app
            .oneshot(builder.body(Body::empty()).expect("request"))
            .await
            .expect("search must respond");
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("read body");
        let value: serde_json::Value =
            serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null);
        (status, value)
    }

    #[tokio::test]
    async fn search_requires_authentication() {
        let (state, dir) = test_state().await;
        seed(&state.db).await;
        let (status, body) = get(test_app(state), "/api/v1/search?q=report", None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(body["code"], "unauthorized");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn name_and_content_search_return_highlighted_hits() {
        let (state, dir) = test_state().await;
        seed(&state.db).await;
        let app = test_app(state);
        let (status, body) = get(app.clone(), "/api/v1/search?q=report", Some("user-1")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["items"].as_array().expect("items array").len(), 1);
        assert_eq!(body["items"][0]["id"], "file-1");
        assert!(
            body["items"][0]["name_highlight"]
                .as_str()
                .expect("highlight")
                .contains("<mark>"),
            "name highlight must mark the match: {}",
            body["items"][0]["name_highlight"]
        );
        let (status, body) = get(app, "/api/v1/search?q=revenue", Some("user-1")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["items"].as_array().expect("items array").len(), 1);
        assert_eq!(body["items"][0]["id"], "file-1");
        assert!(
            body["items"][0]["excerpt"]
                .as_str()
                .expect("excerpt")
                .contains("<mark>"),
            "content excerpt must mark the match: {}",
            body["items"][0]["excerpt"]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn search_is_scoped_to_the_callers_files() {
        let (state, dir) = test_state().await;
        seed(&state.db).await;
        let app = test_app(state);
        // user-1 cannot see user-2's file, even by content.
        let (status, body) = get(app.clone(), "/api/v1/search?q=apples", Some("user-1")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["items"].as_array().expect("items array").len(), 0);
        // An admin sees every user's files.
        let builder = Request::builder()
            .uri("/api/v1/search?q=apples")
            .header("x-test-user-id", "user-1")
            .header("x-test-admin", "true");
        let response = app
            .oneshot(builder.body(Body::empty()).expect("request"))
            .await
            .expect("search must respond");
        assert_eq!(response.status(), StatusCode::OK);
        let body_bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("read body");
        let body: serde_json::Value = serde_json::from_slice(&body_bytes).expect("json");
        assert_eq!(body["items"].as_array().expect("items array").len(), 1);
        assert_eq!(body["items"][0]["id"], "file-2");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn hostile_query_input_is_sanitised_not_an_error() {
        let (state, dir) = test_state().await;
        seed(&state.db).await;
        let app = test_app(state);
        for query in [
            "report*",
            "\"unbalanced",
            "(report OR list) NOT x",
            "NEAR(report list)",
            "{name}: report",
            "report; DROP TABLE files; --",
        ] {
            let uri = format!("/api/v1/search?q={}", urlencoding(query));
            let (status, _) = get(app.clone(), &uri, Some("user-1")).await;
            assert_eq!(status, StatusCode::OK, "query {query:?} must not error");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Percent-encode a query value without pulling in a crate: only the
    /// characters the hostile-query test uses need encoding.
    fn urlencoding(value: &str) -> String {
        let mut out = String::new();
        for ch in value.chars() {
            match ch {
                ' ' => out.push_str("%20"),
                '"' => out.push_str("%22"),
                '(' => out.push_str("%28"),
                ')' => out.push_str("%29"),
                '*' => out.push_str("%2A"),
                ':' => out.push_str("%3A"),
                ';' => out.push_str("%3B"),
                '{' => out.push_str("%7B"),
                '}' => out.push_str("%7D"),
                _ => out.push(ch),
            }
        }
        out
    }

    #[tokio::test]
    async fn empty_query_and_bad_cursor_are_validation_errors() {
        let (state, dir) = test_state().await;
        seed(&state.db).await;
        let app = test_app(state);
        let (status, body) = get(app.clone(), "/api/v1/search?q=%20%20", Some("user-1")).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(body["message"], "search.empty_query");
        let (status, _) = get(
            app,
            "/api/v1/search?q=report&page_token=!!!bad!!!",
            Some("user-1"),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn cursor_pagination_pages_without_repeats() {
        let (state, dir) = test_state().await;
        seed(&state.db).await;
        // One more file for user-1 so there are two hits for "txt".
        sqlx::query(
            "INSERT INTO files (id, folder_id, owner_id, name, detected_mime, category, \
             search_content, search_indexed, created_at, updated_at) \
             VALUES ('file-3', 'folder-user-1', 'user-1', 'Another txt.txt', 'text/plain', 'other', 'txt content', 1, 2000, 2000)",
        )
        .execute(state.db.pool())
        .await
        .expect("seed file");
        let app = test_app(state);
        let (status, first) = get(
            app.clone(),
            "/api/v1/search?q=txt&page_size=1",
            Some("user-1"),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(first["items"].as_array().expect("items array").len(), 1);
        let token = first["next_page_token"]
            .as_str()
            .expect("a second page must exist")
            .to_string();
        let uri = format!("/api/v1/search?q=txt&page_size=1&page_token={token}");
        let (status, second) = get(app, &uri, Some("user-1")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(second["items"].as_array().expect("items array").len(), 1);
        assert_ne!(first["items"][0]["id"], second["items"][0]["id"]);
        assert!(second["next_page_token"].is_null());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
