//! Integration tests for the activity read side (doc 02 FR-L1–L11,
//! AC19, AC20): timeline day grouping + filters + cursor pagination,
//! log filters + scoping, export admin-only + writes an audit event,
//! the append-only trigger blocks UPDATE/DELETE, retention archiving
//! never silently deletes.

mod common;

use axum::http::Method;
use common::{call, call_raw, count_events, seed_fixture, test_app};
use open_drive_core::config::MILLIS_PER_DAY;
use open_drive_core::db::now_epoch_ms;
use open_drive_core::services::RequestMeta;
use open_drive_core::services::activity::{
    archive_expired_activity, day_string, record_preview_if_configured,
};
use serde_json::json;

const OWNER: Option<(&str, bool)> = Some(("user-owner", false));
const ADMIN: Option<(&str, bool)> = Some(("user-admin", true));
const OTHER: Option<(&str, bool)> = Some(("user-other", false));

/// Generate a few events on file-1: a share + two comments.
async fn generate_events(app: &common::TestApp) {
    call(
        &app.app,
        Method::POST,
        "/v1/shares",
        OWNER,
        Some(json!({ "file_id": "file-1", "role": "viewer" })),
    )
    .await;
    call(
        &app.app,
        Method::POST,
        "/v1/files/file-1/comments",
        OWNER,
        Some(json!({ "body": "First" })),
    )
    .await;
    call(
        &app.app,
        Method::POST,
        "/v1/files/file-1/comments",
        ADMIN,
        Some(json!({ "body": "Second" })),
    )
    .await;
}

#[tokio::test]
async fn timeline_renders_keys_params_and_day_grouping() {
    let app = test_app().await;
    seed_fixture(&app.db).await;
    generate_events(&app).await;
    let (status, page) = call(
        &app.app,
        Method::GET,
        "/v1/files/file-1/activity",
        OWNER,
        None,
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK);
    let rows = page["rows"].as_array().expect("rows");
    assert_eq!(rows.len(), 3);
    // Reverse-chronological: the newest event first.
    assert_eq!(rows[0]["key"], "comment.created");
    // Structured {key, params} rows, never raw payloads.
    assert_eq!(rows[0]["params"]["file_name"], "report.pdf");
    assert!(rows[0]["params"].is_object());
    // Day grouping data: every row carries today's UTC day.
    let today = day_string(now_epoch_ms());
    for row in rows {
        assert_eq!(row["day"], today);
    }
    assert_eq!(page["days"], json!([today]));
    assert!(page["next_page_token"].is_null());
    // The name snapshot survives a rename: rename the file, the old
    // rows still carry "report.pdf".
    sqlx::query("UPDATE files SET name = 'renamed.pdf' WHERE id = 'file-1'")
        .execute(app.db.pool())
        .await
        .expect("rename file");
    let (status, page) = call(
        &app.app,
        Method::GET,
        "/v1/files/file-1/activity",
        OWNER,
        None,
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK);
    let rows = page["rows"].as_array().expect("rows");
    assert!(
        rows.iter()
            .all(|row| row["params"]["file_name"] == "report.pdf")
    );
}

#[tokio::test]
async fn timeline_filters_and_cursor_pagination() {
    let app = test_app().await;
    seed_fixture(&app.db).await;
    generate_events(&app).await;

    // Category filter (sharing only).
    let (status, page) = call(
        &app.app,
        Method::GET,
        "/v1/files/file-1/activity?category=sharing",
        OWNER,
        None,
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK);
    let rows = page["rows"].as_array().expect("rows");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["key"], "share.created");

    // Actor filter.
    let (status, page) = call(
        &app.app,
        Method::GET,
        "/v1/files/file-1/activity?actor_id=user-admin",
        OWNER,
        None,
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK);
    assert_eq!(page["rows"].as_array().expect("rows").len(), 1);

    // Unknown category is a validation error.
    let (status, _) = call(
        &app.app,
        Method::GET,
        "/v1/files/file-1/activity?category=nope",
        OWNER,
        None,
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::UNPROCESSABLE_ENTITY);

    // Cursor pagination: 2 per page, no duplicates across pages.
    let (status, first) = call(
        &app.app,
        Method::GET,
        "/v1/files/file-1/activity?page_size=2",
        OWNER,
        None,
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK);
    assert_eq!(first["rows"].as_array().expect("rows").len(), 2);
    let token = first["next_page_token"]
        .as_str()
        .expect("next token")
        .to_string();
    let (status, second) = call(
        &app.app,
        Method::GET,
        &format!("/v1/files/file-1/activity?page_size=2&page_token={token}"),
        OWNER,
        None,
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK);
    assert_eq!(second["rows"].as_array().expect("rows").len(), 1);
    assert!(second["next_page_token"].is_null());
    let first_ids: Vec<&str> = first["rows"]
        .as_array()
        .expect("rows")
        .iter()
        .map(|row| row["id"].as_str().expect("id"))
        .collect();
    let second_ids: Vec<&str> = second["rows"]
        .as_array()
        .expect("rows")
        .iter()
        .map(|row| row["id"].as_str().expect("id"))
        .collect();
    assert!(first_ids.iter().all(|id| !second_ids.contains(id)));

    // A user without file access may not read the timeline.
    let (status, _) = call(
        &app.app,
        Method::GET,
        "/v1/files/file-1/activity",
        OTHER,
        None,
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn log_scoping_filters_and_pagination() {
    let app = test_app().await;
    seed_fixture(&app.db).await;
    generate_events(&app).await;

    // A plain user sees only their own rows (2: share + own comment).
    let (status, page) = call(&app.app, Method::GET, "/v1/activity", OWNER, None).await;
    assert_eq!(status, axum::http::StatusCode::OK);
    let rows = page["rows"].as_array().expect("rows");
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|row| row["actor_id"] == "user-owner"));

    // An admin sees all rows.
    let (status, page) = call(&app.app, Method::GET, "/v1/activity", ADMIN, None).await;
    assert_eq!(status, axum::http::StatusCode::OK);
    assert_eq!(page["rows"].as_array().expect("rows").len(), 3);

    // Action filter.
    let (status, page) = call(
        &app.app,
        Method::GET,
        "/v1/activity?action=share.created",
        ADMIN,
        None,
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK);
    assert_eq!(page["rows"].as_array().expect("rows").len(), 1);

    // Resource filter (matches target_id or file_id).
    let (status, page) = call(
        &app.app,
        Method::GET,
        "/v1/activity?resource_id=file-1",
        ADMIN,
        None,
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK);
    assert_eq!(page["rows"].as_array().expect("rows").len(), 3);

    // Date-range filter that excludes everything.
    let future = now_epoch_ms() + MILLIS_PER_DAY;
    let (status, page) = call(
        &app.app,
        Method::GET,
        &format!("/v1/activity?from={future}"),
        ADMIN,
        None,
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK);
    assert_eq!(page["rows"].as_array().expect("rows").len(), 0);

    // Unknown action is a validation error.
    let (status, _) = call(
        &app.app,
        Method::GET,
        "/v1/activity?action=file.exploded",
        ADMIN,
        None,
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::UNPROCESSABLE_ENTITY);

    // Unauthenticated callers are refused.
    let (status, _) = call(&app.app, Method::GET, "/v1/activity", None, None).await;
    assert_eq!(status, axum::http::StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn export_is_admin_only_and_writes_an_audit_event() {
    let app = test_app().await;
    seed_fixture(&app.db).await;
    generate_events(&app).await;

    let (status, _, _) = call_raw(
        &app.app,
        Method::GET,
        "/v1/activity/export?format=csv",
        OWNER,
        None,
        &[],
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::FORBIDDEN);

    // JSON export first: 3 rows (the export event is recorded after
    // the bytes are built, so it is not included in its own export).
    let (status, _, bytes) = call_raw(
        &app.app,
        Method::GET,
        "/v1/activity/export?format=json",
        ADMIN,
        None,
        &[],
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK);
    let exported: serde_json::Value = serde_json::from_slice(&bytes).expect("json export");
    assert_eq!(exported.as_array().expect("array").len(), 3);

    let (status, headers, bytes) = call_raw(
        &app.app,
        Method::GET,
        "/v1/activity/export?format=csv",
        ADMIN,
        None,
        &[],
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK);
    assert_eq!(
        headers
            .get("content-type")
            .expect("content type")
            .to_str()
            .expect("str"),
        "text/csv"
    );
    let csv = String::from_utf8(bytes).expect("csv is utf-8");
    let mut lines = csv.lines();
    assert!(
        lines
            .next()
            .expect("header")
            .starts_with("seq,id,occurred_at,actor_kind,actor_id,action")
    );
    assert!(csv.contains("share.created"));
    assert!(csv.contains("comment.created"));

    // Exporting itself wrote an audit event (FR-L7).
    assert_eq!(count_events(&app.db, "system.log_exported", None).await, 2);

    // Unknown format is a validation error.
    let (status, _, _) = call_raw(
        &app.app,
        Method::GET,
        "/v1/activity/export?format=xml",
        ADMIN,
        None,
        &[],
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn append_only_trigger_blocks_update_and_delete() {
    let app = test_app().await;
    seed_fixture(&app.db).await;
    generate_events(&app).await;
    let update = sqlx::query(
        "UPDATE activity_events SET event_type = 'file.deleted' WHERE event_type = 'share.created'",
    )
    .execute(app.db.pool())
    .await;
    assert!(update.is_err(), "UPDATE on activity_events must be blocked");
    let delete = sqlx::query("DELETE FROM activity_events WHERE event_type = 'share.created'")
        .execute(app.db.pool())
        .await;
    assert!(delete.is_err(), "DELETE on activity_events must be blocked");
    // The rows are still there.
    assert_eq!(count_events(&app.db, "share.created", None).await, 1);
}

#[tokio::test]
async fn retention_archiving_never_silently_deletes() {
    let app = test_app().await;
    seed_fixture(&app.db).await;
    generate_events(&app).await;
    let now_ms = now_epoch_ms();
    let old_ms = now_ms - 200 * MILLIS_PER_DAY;
    // One expired row (200 days old) inserted directly: audit::record
    // always stamps server time, so old rows only arrive via SQL here.
    sqlx::query(
        "INSERT INTO activity_events (id, file_id, event_type, actor_kind, occurred_at, details, outcome) \
         VALUES ('evt-old', 'file-1', 'file.uploaded', 'user', ?, '{}', 'success')",
    )
    .bind(old_ms)
    .execute(app.db.pool())
    .await
    .expect("insert old event");

    let cutoff = now_ms - 180 * MILLIS_PER_DAY;
    let report = archive_expired_activity(
        &app.db,
        &app_config(&app),
        Some(cutoff),
        &RequestMeta::default(),
    )
    .await
    .expect("archive run");
    assert_eq!(report.archived_count, 1);
    let archive_path = report.archive_path.expect("archive file");
    let archived = std::fs::read_to_string(&archive_path).expect("read archive file");
    assert!(archived.contains("evt-old"));
    assert!(archived.contains("file.uploaded"));
    // The row is gone — but only after the archive file existed.
    let remaining: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM activity_events WHERE id = 'evt-old'")
            .fetch_one(app.db.pool())
            .await
            .expect("count old row");
    assert_eq!(remaining, 0);
    // The fresh rows survived.
    assert_eq!(count_events(&app.db, "share.created", None).await, 1);
    // The archiving itself is recorded.
    assert_eq!(count_events(&app.db, "system.log_archived", None).await, 1);
    // The trigger is back in place: UPDATE is still blocked.
    let update = sqlx::query(
        "UPDATE activity_events SET event_type = 'file.deleted' WHERE event_type = 'share.created'",
    )
    .execute(app.db.pool())
    .await;
    assert!(update.is_err(), "trigger must be recreated after archiving");
    // A second run archives nothing.
    let report = archive_expired_activity(
        &app.db,
        &app_config(&app),
        Some(cutoff),
        &RequestMeta::default(),
    )
    .await
    .expect("second archive run");
    assert_eq!(report.archived_count, 0);
    assert!(report.archive_path.is_none());
}

/// Read the test app's config back out of the database handle's pool is
/// impossible, so the archive tests rebuild the same test config from
/// the app's temp dir: the archive dir is `<dir>/archive`.
fn app_config(app: &common::TestApp) -> open_drive_core::config::Config {
    let mut vars = std::collections::HashMap::new();
    vars.insert(
        "OPEN_DRIVE_DATABASE_URL".to_string(),
        "sqlite://:memory:".to_string(),
    );
    vars.insert(
        "OPEN_DRIVE_SECRET_KEY".to_string(),
        "test-only-secret-key".to_string(),
    );
    vars.insert(
        "OPEN_DRIVE_ACTIVITY_ARCHIVE_DIR".to_string(),
        app.dir.join("archive").display().to_string(),
    );
    open_drive_core::config::Config::from_map(&vars).expect("test config")
}

#[tokio::test]
async fn preview_logging_follows_the_config_flags() {
    let app = test_app().await;
    seed_fixture(&app.db).await;
    let config = app_config(&app);
    let meta = RequestMeta::default();
    // Shared-file previews are logged by default (FR-L10).
    record_preview_if_configured(
        &app.db,
        &config,
        None,
        "file-1",
        Some("report.pdf"),
        true,
        &meta,
    )
    .await
    .expect("shared preview log");
    assert_eq!(count_events(&app.db, "file.previewed", None).await, 1);
    // Own-file previews are NOT logged by default (FR-L10).
    record_preview_if_configured(
        &app.db,
        &config,
        Some("user-owner"),
        "file-1",
        Some("report.pdf"),
        false,
        &meta,
    )
    .await
    .expect("own preview log");
    assert_eq!(count_events(&app.db, "file.previewed", None).await, 1);
}
