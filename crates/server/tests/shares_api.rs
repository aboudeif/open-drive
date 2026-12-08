//! Integration tests for share links (doc 02 FR-S1–S6, AC16, AC17):
//! roles behave per spec, revoked/expired/wrong-password denied,
//! expiry emits `share.link_expired`, visibility changes emit
//! `share.visibility_changed`.

mod common;

use axum::http::Method;
use common::{call, call_raw, count_events, seed_fixture, test_app};
use open_drive_core::config::{MILLIS_PER_DAY, MILLIS_PER_SECOND, SHARE_TOKEN_BYTES};
use open_drive_core::db::now_epoch_ms;
use open_drive_core::services::shares::{check_download_allowed, expire_due_shares};
use serde_json::json;

const OWNER: Option<(&str, bool)> = Some(("user-owner", false));
const ADMIN: Option<(&str, bool)> = Some(("user-admin", true));
const OTHER: Option<(&str, bool)> = Some(("user-other", false));

async fn create_share(
    app: &axum::Router,
    user: Option<(&str, bool)>,
    body: serde_json::Value,
) -> (axum::http::StatusCode, serde_json::Value) {
    call(app, Method::POST, "/v1/shares", user, Some(body)).await
}

#[tokio::test]
async fn create_and_read_public_metadata() {
    let app = test_app().await;
    seed_fixture(&app.db).await;
    let (status, created) = create_share(
        &app.app,
        OWNER,
        json!({ "file_id": "file-1", "role": "viewer", "label": "for review" }),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK);
    let token = created["token"].as_str().expect("token returned once");
    assert_eq!(token.len(), SHARE_TOKEN_BYTES * 2);
    assert!(
        created["url"]
            .as_str()
            .expect("url")
            .ends_with(&format!("/s/{token}"))
    );
    assert_eq!(created["role"], "viewer");
    // Default expiry (FR-S5): 30 days from now.
    let expires_at = created["expires_at"].as_i64().expect("default expiry");
    let now_ms = now_epoch_ms();
    assert!(expires_at > now_ms);
    assert!(expires_at <= now_ms + 30 * MILLIS_PER_DAY);

    let (status, meta) = call(
        &app.app,
        Method::GET,
        &format!("/v1/shares/{token}"),
        None,
        None,
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK);
    assert_eq!(meta["item"]["name"], "report.pdf");
    assert_eq!(meta["item"]["kind"], "file");
    assert_eq!(meta["has_password"], false);
    assert_eq!(meta["label"], "for review");
    assert_eq!(count_events(&app.db, "share.created", None).await, 1);

    // Unknown tokens are 404.
    let (status, _) = call(
        &app.app,
        Method::GET,
        "/v1/shares/does-not-exist",
        None,
        None,
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn non_owner_cannot_create_and_anonymous_cannot_create() {
    let app = test_app().await;
    seed_fixture(&app.db).await;
    let (status, _) = create_share(
        &app.app,
        OTHER,
        json!({ "file_id": "file-1", "role": "viewer" }),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::FORBIDDEN);
    let (status, _) = create_share(
        &app.app,
        None,
        json!({ "file_id": "file-1", "role": "viewer" }),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn create_validation_rejects_bad_requests() {
    let app = test_app().await;
    seed_fixture(&app.db).await;
    // Both targets.
    let (status, _) = create_share(
        &app.app,
        OWNER,
        json!({ "file_id": "file-1", "folder_id": "folder-1", "role": "viewer" }),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::UNPROCESSABLE_ENTITY);
    // Neither target.
    let (status, _) = create_share(&app.app, OWNER, json!({ "role": "viewer" })).await;
    assert_eq!(status, axum::http::StatusCode::UNPROCESSABLE_ENTITY);
    // Unknown role.
    let (status, _) = create_share(
        &app.app,
        OWNER,
        json!({ "file_id": "file-1", "role": "owner" }),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::UNPROCESSABLE_ENTITY);
    // Expiry in the past.
    let (status, _) = create_share(
        &app.app,
        OWNER,
        json!({ "file_id": "file-1", "role": "viewer", "expires_at": 1 }),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::UNPROCESSABLE_ENTITY);
    // Download limit below one.
    let (status, _) = create_share(
        &app.app,
        OWNER,
        json!({ "file_id": "file-1", "role": "viewer", "download_limit": 0 }),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::UNPROCESSABLE_ENTITY);
    // Password too short.
    let (status, _) = create_share(
        &app.app,
        OWNER,
        json!({ "file_id": "file-1", "role": "viewer", "password": "short" }),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn preview_honours_each_role_exactly() {
    let app = test_app().await;
    seed_fixture(&app.db).await;
    for (role, can_list, can_download, can_upload, item_count) in [
        ("viewer", true, true, false, 2),
        ("editor", true, true, true, 2),
        ("uploader", false, false, true, 0),
    ] {
        let (status, created) = create_share(
            &app.app,
            OWNER,
            json!({ "folder_id": "folder-1", "role": role }),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::OK);
        let token = created["token"].as_str().expect("token").to_string();
        let (status, preview) = call(
            &app.app,
            Method::GET,
            &format!("/s/{token}/preview"),
            None,
            None,
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::OK);
        assert_eq!(preview["can_list"], can_list, "role {role}");
        assert_eq!(preview["can_download"], can_download, "role {role}");
        assert_eq!(preview["can_upload"], can_upload, "role {role}");
        assert_eq!(
            preview["items"].as_array().expect("items").len(),
            item_count,
            "role {role}"
        );
        // No GPS / owner data leaks into the shared view (D6).
        assert!(preview["items"][0].get("has_gps").is_none());
    }

    // hide_download blocks downloads on a viewer link (deterrent-only).
    let (status, created) = create_share(
        &app.app,
        OWNER,
        json!({ "file_id": "file-1", "role": "viewer", "hide_download": true }),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK);
    let token = created["token"].as_str().expect("token").to_string();
    let (status, preview) = call(
        &app.app,
        Method::GET,
        &format!("/s/{token}/preview"),
        None,
        None,
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK);
    assert_eq!(preview["can_download"], false);
    assert_eq!(preview["items"].as_array().expect("items").len(), 1);
}

#[tokio::test]
async fn password_share_unlock_flow() {
    let app = test_app().await;
    seed_fixture(&app.db).await;
    let (status, created) = create_share(
        &app.app,
        OWNER,
        json!({ "file_id": "file-1", "role": "viewer", "password": "correct horse battery staple" }),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK);
    let token = created["token"].as_str().expect("token").to_string();

    // Preview without a session is denied.
    let (status, _) = call(
        &app.app,
        Method::GET,
        &format!("/s/{token}/preview"),
        None,
        None,
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::UNAUTHORIZED);

    // Wrong password: denied + access_denied recorded (FR-L2).
    let (status, _) = call(
        &app.app,
        Method::POST,
        &format!("/v1/shares/{token}/unlock"),
        None,
        Some(json!({ "password": "wrong password" })),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::UNAUTHORIZED);
    assert_eq!(count_events(&app.db, "system.access_denied", None).await, 1);

    // Right password: a short-lived session is minted.
    let (status, session) = call(
        &app.app,
        Method::POST,
        &format!("/v1/shares/{token}/unlock"),
        None,
        Some(json!({ "password": "correct horse battery staple" })),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK);
    let session_token = session["session_token"]
        .as_str()
        .expect("session token")
        .to_string();
    assert_eq!(session_token.len(), SHARE_TOKEN_BYTES * 2);
    assert!(session["expires_at"].as_i64().expect("expiry") > now_epoch_ms());

    // Preview with the session works; with a bogus session it does not.
    let (status, _headers, preview) = call_raw(
        &app.app,
        Method::GET,
        &format!("/s/{token}/preview"),
        None,
        None,
        &[("x-share-session", &session_token)],
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK);
    assert!(!preview.is_empty());
    let (status, _, _) = call_raw(
        &app.app,
        Method::GET,
        &format!("/s/{token}/preview"),
        None,
        None,
        &[("x-share-session", "bogus-session-token")],
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn revoke_is_instant_and_only_for_creator_or_admin() {
    let app = test_app().await;
    seed_fixture(&app.db).await;
    let (status, created) = create_share(
        &app.app,
        OWNER,
        json!({ "file_id": "file-1", "role": "viewer" }),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK);
    let token = created["token"].as_str().expect("token").to_string();
    let share_id = created["id"].as_str().expect("id").to_string();

    // Another user may not revoke.
    let (status, _) = call(
        &app.app,
        Method::DELETE,
        &format!("/v1/shares/{share_id}"),
        OTHER,
        None,
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::FORBIDDEN);

    // The creator revokes: metadata and preview go 404 at once.
    let (status, revoked) = call(
        &app.app,
        Method::DELETE,
        &format!("/v1/shares/{share_id}"),
        OWNER,
        None,
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK);
    assert!(revoked["revoked_at"].as_i64().is_some());
    assert_eq!(
        count_events(&app.db, "share.revoked", Some(&share_id)).await,
        1
    );
    let (status, _) = call(
        &app.app,
        Method::GET,
        &format!("/v1/shares/{token}"),
        None,
        None,
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::NOT_FOUND);
    let (status, _) = call(
        &app.app,
        Method::GET,
        &format!("/s/{token}/preview"),
        None,
        None,
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::NOT_FOUND);

    // Revoking again is a no-op success with no second event.
    let (status, _) = call(
        &app.app,
        Method::DELETE,
        &format!("/v1/shares/{share_id}"),
        ADMIN,
        None,
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK);
    assert_eq!(
        count_events(&app.db, "share.revoked", Some(&share_id)).await,
        1
    );
}

#[tokio::test]
async fn expiry_emits_link_expired_and_denies_access() {
    let app = test_app().await;
    seed_fixture(&app.db).await;
    // Insert an already-expired share directly (the API refuses past
    // expiries, so the sweep's input is built by hand).
    let now_ms = now_epoch_ms();
    sqlx::query(
        "INSERT INTO shares (id, token, file_id, folder_id, role, password_hash, expires_at, \
         download_limit, download_count, hide_download, label, created_by, revoked_at, created_at) \
         VALUES ('share-expired', 'expired-token-0123456789abcdef', 'file-1', NULL, 'viewer', \
         NULL, ?, NULL, 0, 0, NULL, 'user-owner', NULL, ?)",
    )
    .bind(now_ms - MILLIS_PER_SECOND)
    .bind(now_ms - 2 * MILLIS_PER_SECOND)
    .execute(app.db.pool())
    .await
    .expect("insert expired share");

    let expired = expire_due_shares(&app.db, &open_drive_core::services::RequestMeta::default())
        .await
        .expect("sweep");
    assert_eq!(expired, vec!["share-expired".to_string()]);
    assert_eq!(
        count_events(&app.db, "share.link_expired", Some("share-expired")).await,
        1
    );
    // The sweep is idempotent: no second event.
    let expired = expire_due_shares(&app.db, &open_drive_core::services::RequestMeta::default())
        .await
        .expect("second sweep");
    assert!(expired.is_empty());
    assert_eq!(
        count_events(&app.db, "share.link_expired", Some("share-expired")).await,
        1
    );
    // The expired link denies access (and the file itself is untouched).
    let (status, _) = call(
        &app.app,
        Method::GET,
        "/v1/shares/expired-token-0123456789abcdef",
        None,
        None,
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::NOT_FOUND);
    let files: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM files WHERE id = 'file-1'")
        .fetch_one(app.db.pool())
        .await
        .expect("file still exists");
    assert_eq!(files, 1);
}

#[tokio::test]
async fn download_limit_is_enforced_by_the_service_check() {
    let app = test_app().await;
    seed_fixture(&app.db).await;
    let (status, created) = create_share(
        &app.app,
        OWNER,
        json!({ "file_id": "file-1", "role": "viewer", "download_limit": 1 }),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK);
    let share_id = created["id"].as_str().expect("id").to_string();
    let share = open_drive_core::services::shares::find_share_by_token(
        &app.db,
        created["token"].as_str().expect("token"),
    )
    .await
    .expect("find share")
    .expect("share exists");
    assert!(check_download_allowed(&share, now_epoch_ms()).is_ok());
    // Simulate one download through the counter (Stream 3's content
    // endpoint calls increment_download_count_tx in its own transaction).
    sqlx::query("UPDATE shares SET download_count = 1 WHERE id = ?")
        .bind(&share_id)
        .execute(app.db.pool())
        .await
        .expect("bump count");
    let share = open_drive_core::services::shares::find_share_by_token(
        &app.db,
        created["token"].as_str().expect("token"),
    )
    .await
    .expect("find share")
    .expect("share exists");
    assert!(check_download_allowed(&share, now_epoch_ms()).is_err());
}

#[tokio::test]
async fn update_share_emits_changed_and_visibility_events() {
    let app = test_app().await;
    seed_fixture(&app.db).await;
    let (status, created) = create_share(
        &app.app,
        OWNER,
        json!({ "file_id": "file-1", "role": "viewer" }),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK);
    let token = created["token"].as_str().expect("token").to_string();
    let share_id = created["id"].as_str().expect("id").to_string();

    let (status, updated) = call(
        &app.app,
        Method::PATCH,
        &format!("/v1/shares/{share_id}"),
        OWNER,
        Some(json!({ "hide_download": true, "label": "no downloads" })),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK);
    assert_eq!(updated["hide_download"], true);
    assert_eq!(updated["label"], "no downloads");
    assert_eq!(
        count_events(&app.db, "share.changed", Some(&share_id)).await,
        1
    );
    assert_eq!(
        count_events(&app.db, "share.visibility_changed", Some(&share_id)).await,
        1
    );
    // The visibility change takes effect in the preview at once.
    let (status, preview) = call(
        &app.app,
        Method::GET,
        &format!("/s/{token}/preview"),
        None,
        None,
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK);
    assert_eq!(preview["can_download"], false);

    // Another user may not update.
    let (status, _) = call(
        &app.app,
        Method::PATCH,
        &format!("/v1/shares/{share_id}"),
        OTHER,
        Some(json!({ "label": "hijack" })),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::FORBIDDEN);
}
