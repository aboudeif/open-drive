//! Integration tests for comments + notifications (doc 02 FR-M1–M8,
//! AC18): one-level threading, @mentions (no access = no notification,
//! no access granted), resolve/reopen only via the reply action,
//! author-only edit, soft-delete tombstone, read markers.

mod common;

use axum::http::Method;
use common::{call, count_events, seed_fixture, test_app};
use serde_json::json;

const OWNER: Option<(&str, bool)> = Some(("user-owner", false));
const ADMIN: Option<(&str, bool)> = Some(("user-admin", true));
const OTHER: Option<(&str, bool)> = Some(("user-other", false));

async fn post_comment(
    app: &axum::Router,
    user: Option<(&str, bool)>,
    file_id: &str,
    body: &str,
) -> (axum::http::StatusCode, serde_json::Value) {
    call(
        app,
        Method::POST,
        &format!("/v1/files/{file_id}/comments"),
        user,
        Some(json!({ "body": body })),
    )
    .await
}

async fn list_comments(
    app: &axum::Router,
    user: Option<(&str, bool)>,
    file_id: &str,
    extra: &str,
) -> (axum::http::StatusCode, serde_json::Value) {
    call(
        app,
        Method::GET,
        &format!("/v1/files/{file_id}/comments{extra}"),
        user,
        None,
    )
    .await
}

#[tokio::test]
async fn top_level_comment_and_thread_listing() {
    let app = test_app().await;
    seed_fixture(&app.db).await;
    let (status, comment) = post_comment(&app.app, OWNER, "file-1", "First comment").await;
    assert_eq!(status, axum::http::StatusCode::OK);
    let comment_id = comment["id"].as_str().expect("id").to_string();
    assert_eq!(comment["body"], "First comment");
    assert_eq!(comment["resolved"], false);
    assert_eq!(comment["deleted"], false);
    assert_eq!(count_events(&app.db, "comment.created", None).await, 1);

    // A reply lands under the top-level comment.
    let (status, reply) = call(
        &app.app,
        Method::POST,
        &format!("/v1/files/file-1/comments/{comment_id}/replies"),
        ADMIN,
        Some(json!({ "body": "A reply" })),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK);
    assert_eq!(reply["parent_comment_id"], comment_id);
    assert_eq!(count_events(&app.db, "comment.replied", None).await, 1);

    let (status, page) = list_comments(&app.app, OWNER, "file-1", "").await;
    assert_eq!(status, axum::http::StatusCode::OK);
    let threads = page["threads"].as_array().expect("threads");
    assert_eq!(threads.len(), 1);
    assert_eq!(threads[0]["replies"].as_array().expect("replies").len(), 1);
    // The owner's first list reports the comments as unread; the second
    // list reports none (the read marker advanced, FR-M5).
    assert!(page["unread_count"].as_i64().expect("unread") >= 1);
    let (status, page) = list_comments(&app.app, OWNER, "file-1", "").await;
    assert_eq!(status, axum::http::StatusCode::OK);
    assert_eq!(page["unread_count"], 0);
}

#[tokio::test]
async fn reply_to_a_reply_is_rejected() {
    let app = test_app().await;
    seed_fixture(&app.db).await;
    let (_, comment) = post_comment(&app.app, OWNER, "file-1", "Top").await;
    let top_id = comment["id"].as_str().expect("id").to_string();
    let (_, reply) = call(
        &app.app,
        Method::POST,
        &format!("/v1/files/file-1/comments/{top_id}/replies"),
        OWNER,
        Some(json!({ "body": "Reply" })),
    )
    .await;
    let reply_id = reply["id"].as_str().expect("id").to_string();
    // A reply's parent MUST be a top-level comment (FR-M1).
    let (status, _) = call(
        &app.app,
        Method::POST,
        &format!("/v1/files/file-1/comments/{reply_id}/replies"),
        OWNER,
        Some(json!({ "body": "Nested reply" })),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn non_owner_cannot_comment() {
    let app = test_app().await;
    seed_fixture(&app.db).await;
    let (status, _) = post_comment(&app.app, OTHER, "file-1", "Hello").await;
    assert_eq!(status, axum::http::StatusCode::FORBIDDEN);
    let (status, _) = post_comment(&app.app, None, "file-1", "Hello").await;
    assert_eq!(status, axum::http::StatusCode::UNAUTHORIZED);
    let (status, _) = list_comments(&app.app, OTHER, "file-1", "").await;
    assert_eq!(status, axum::http::StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn mentions_notify_only_users_with_access() {
    let app = test_app().await;
    seed_fixture(&app.db).await;
    // The owner mentions the admin (has access) and the other user
    // (no access): only the admin gets a mention row + notification.
    let (status, comment) = post_comment(
        &app.app,
        OWNER,
        "file-1",
        "Hi @admin@example.com and @other@example.com, please look",
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK);
    let comment_id = comment["id"].as_str().expect("id").to_string();
    let mentions: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM comment_mentions WHERE comment_id = ?")
            .bind(&comment_id)
            .fetch_one(app.db.pool())
            .await
            .expect("count mentions");
    assert_eq!(mentions, 1);
    let mentioned: String =
        sqlx::query_scalar("SELECT mentioned_user_id FROM comment_mentions WHERE comment_id = ?")
            .bind(&comment_id)
            .fetch_one(app.db.pool())
            .await
            .expect("mentioned user");
    assert_eq!(mentioned, "user-admin");

    let (status, page) = call(&app.app, Method::GET, "/v1/notifications", ADMIN, None).await;
    assert_eq!(status, axum::http::StatusCode::OK);
    let kinds: Vec<&str> = page["items"]
        .as_array()
        .expect("items")
        .iter()
        .filter_map(|item| item["kind"].as_str())
        .collect();
    assert!(kinds.contains(&"comment.mention"));
    let (status, page) = call(&app.app, Method::GET, "/v1/notifications", OTHER, None).await;
    assert_eq!(status, axum::http::StatusCode::OK);
    assert_eq!(page["items"].as_array().expect("items").len(), 0);
}

#[tokio::test]
async fn reply_notifies_the_parent_author() {
    let app = test_app().await;
    seed_fixture(&app.db).await;
    let (_, comment) = post_comment(&app.app, OWNER, "file-1", "Top").await;
    let top_id = comment["id"].as_str().expect("id").to_string();
    let (status, _) = call(
        &app.app,
        Method::POST,
        &format!("/v1/files/file-1/comments/{top_id}/replies"),
        ADMIN,
        Some(json!({ "body": "Replying" })),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK);
    let (status, page) = call(&app.app, Method::GET, "/v1/notifications", OWNER, None).await;
    assert_eq!(status, axum::http::StatusCode::OK);
    let kinds: Vec<&str> = page["items"]
        .as_array()
        .expect("items")
        .iter()
        .filter_map(|item| item["kind"].as_str())
        .collect();
    assert!(kinds.contains(&"comment.reply"));
    // The admin (reply author) is not notified about their own reply.
    let (status, page) = call(&app.app, Method::GET, "/v1/notifications", ADMIN, None).await;
    assert_eq!(status, axum::http::StatusCode::OK);
    assert_eq!(page["unread_count"], 0);
}

#[tokio::test]
async fn resolve_reopen_only_via_reply_action() {
    let app = test_app().await;
    seed_fixture(&app.db).await;
    let (_, comment) = post_comment(&app.app, OWNER, "file-1", "Please fix").await;
    let top_id = comment["id"].as_str().expect("id").to_string();

    // Resolve via the reply action.
    let (status, resolved) = call(
        &app.app,
        Method::POST,
        &format!("/v1/files/file-1/comments/{top_id}/replies"),
        OWNER,
        Some(json!({ "action": "resolve" })),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK);
    assert_eq!(resolved["resolved"], true);
    assert!(resolved["resolved_at"].as_i64().is_some());
    assert_eq!(count_events(&app.db, "comment.resolved", None).await, 1);

    // A resolved thread disallows further replies.
    let (status, _) = call(
        &app.app,
        Method::POST,
        &format!("/v1/files/file-1/comments/{top_id}/replies"),
        OWNER,
        Some(json!({ "body": "Too late" })),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::CONFLICT);
    // Double resolve is a conflict, not a silent success.
    let (status, _) = call(
        &app.app,
        Method::POST,
        &format!("/v1/files/file-1/comments/{top_id}/replies"),
        OWNER,
        Some(json!({ "action": "resolve" })),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::CONFLICT);

    // PATCH cannot change `resolved`: editing the body leaves it set.
    let (status, edited) = call(
        &app.app,
        Method::PATCH,
        &format!("/v1/files/file-1/comments/{top_id}"),
        OWNER,
        Some(json!({ "body": "Edited text", "resolved": false })),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK);
    assert_eq!(edited["body"], "Edited text");
    assert_eq!(edited["resolved"], true);

    // Reopen via the reply action, then replies work again.
    let (status, reopened) = call(
        &app.app,
        Method::POST,
        &format!("/v1/files/file-1/comments/{top_id}/replies"),
        OWNER,
        Some(json!({ "action": "reopen" })),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK);
    assert_eq!(reopened["resolved"], false);
    assert_eq!(count_events(&app.db, "comment.reopened", None).await, 1);
    let (status, _) = call(
        &app.app,
        Method::POST,
        &format!("/v1/files/file-1/comments/{top_id}/replies"),
        OWNER,
        Some(json!({ "body": "Now it works" })),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK);

    // An action together with a body is rejected; an unknown action too.
    let (status, _) = call(
        &app.app,
        Method::POST,
        &format!("/v1/files/file-1/comments/{top_id}/replies"),
        OWNER,
        Some(json!({ "action": "resolve", "body": "both" })),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::UNPROCESSABLE_ENTITY);
    let (status, _) = call(
        &app.app,
        Method::POST,
        &format!("/v1/files/file-1/comments/{top_id}/replies"),
        OWNER,
        Some(json!({ "action": "explode" })),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn edit_is_author_only_and_sets_edited_at() {
    let app = test_app().await;
    seed_fixture(&app.db).await;
    let (_, comment) = post_comment(&app.app, ADMIN, "file-1", "Admin note").await;
    let comment_id = comment["id"].as_str().expect("id").to_string();

    // The file owner may NOT edit someone else's comment (only delete
    // for moderation, FR-M4).
    let (status, _) = call(
        &app.app,
        Method::PATCH,
        &format!("/v1/files/file-1/comments/{comment_id}"),
        OWNER,
        Some(json!({ "body": "Hijacked" })),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::FORBIDDEN);

    let (status, edited) = call(
        &app.app,
        Method::PATCH,
        &format!("/v1/files/file-1/comments/{comment_id}"),
        ADMIN,
        Some(json!({ "body": "Admin note (revised)" })),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK);
    assert_eq!(edited["body"], "Admin note (revised)");
    assert!(edited["edited_at"].as_i64().is_some());
    assert_eq!(count_events(&app.db, "comment.edited", None).await, 1);
}

#[tokio::test]
async fn soft_delete_is_a_tombstone_and_replies_stay_visible() {
    let app = test_app().await;
    seed_fixture(&app.db).await;
    let (_, comment) = post_comment(&app.app, OWNER, "file-1", "Top").await;
    let top_id = comment["id"].as_str().expect("id").to_string();
    let (status, _) = call(
        &app.app,
        Method::POST,
        &format!("/v1/files/file-1/comments/{top_id}/replies"),
        ADMIN,
        Some(json!({ "body": "A reply that must survive" })),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK);

    // The author soft-deletes the top-level comment.
    let (status, deleted) = call(
        &app.app,
        Method::DELETE,
        &format!("/v1/files/file-1/comments/{top_id}"),
        OWNER,
        None,
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK);
    assert_eq!(deleted["deleted"], true);
    assert!(deleted["body"].is_null());
    assert_eq!(count_events(&app.db, "comment.deleted", None).await, 1);
    let body_in_db: String = sqlx::query_scalar("SELECT body FROM comments WHERE id = ?")
        .bind(&top_id)
        .fetch_one(app.db.pool())
        .await
        .expect("body cleared in db");
    assert!(body_in_db.is_empty());

    // With include_deleted the tombstone renders with its replies.
    let (status, page) = list_comments(&app.app, OWNER, "file-1", "?include_deleted=true").await;
    assert_eq!(status, axum::http::StatusCode::OK);
    let threads = page["threads"].as_array().expect("threads");
    assert_eq!(threads.len(), 1);
    assert_eq!(threads[0]["comment"]["deleted"], true);
    assert_eq!(threads[0]["replies"].as_array().expect("replies").len(), 1);
    // Without the flag the deleted thread is omitted.
    let (status, page) = list_comments(&app.app, OWNER, "file-1", "").await;
    assert_eq!(status, axum::http::StatusCode::OK);
    assert_eq!(page["threads"].as_array().expect("threads").len(), 0);
}

#[tokio::test]
async fn owner_may_delete_any_comment_for_moderation() {
    let app = test_app().await;
    seed_fixture(&app.db).await;
    let (_, comment) = post_comment(&app.app, ADMIN, "file-1", "Admin note").await;
    let comment_id = comment["id"].as_str().expect("id").to_string();
    let (status, deleted) = call(
        &app.app,
        Method::DELETE,
        &format!("/v1/files/file-1/comments/{comment_id}"),
        OWNER,
        None,
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK);
    assert_eq!(deleted["deleted"], true);
    let details: String = sqlx::query_scalar(
        "SELECT details FROM activity_events WHERE event_type = 'comment.deleted' AND target_id = ?",
    )
    .bind(&comment_id)
    .fetch_one(app.db.pool())
    .await
    .expect("delete event");
    let details: serde_json::Value = serde_json::from_str(&details).expect("details json");
    assert_eq!(details["deleter_is_moderator"], true);
}

#[tokio::test]
async fn comment_body_validation() {
    let app = test_app().await;
    seed_fixture(&app.db).await;
    let (status, _) = post_comment(&app.app, OWNER, "file-1", "   ").await;
    assert_eq!(status, axum::http::StatusCode::UNPROCESSABLE_ENTITY);
    let overlong = "x".repeat(2001);
    let (status, _) = post_comment(&app.app, OWNER, "file-1", &overlong).await;
    assert_eq!(status, axum::http::StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn notifications_mark_read() {
    let app = test_app().await;
    seed_fixture(&app.db).await;
    let (_, comment) = post_comment(&app.app, OWNER, "file-1", "Top").await;
    let top_id = comment["id"].as_str().expect("id").to_string();
    call(
        &app.app,
        Method::POST,
        &format!("/v1/files/file-1/comments/{top_id}/replies"),
        ADMIN,
        Some(json!({ "body": "Reply" })),
    )
    .await;
    let (status, page) = call(&app.app, Method::GET, "/v1/notifications", OWNER, None).await;
    assert_eq!(status, axum::http::StatusCode::OK);
    assert_eq!(page["unread_count"], 1);
    let notification_id = page["items"][0]["id"].as_str().expect("id").to_string();

    // Another user's notification cannot be marked read by the owner.
    let (status, _) = call(
        &app.app,
        Method::POST,
        &format!("/v1/notifications/{notification_id}/read"),
        OTHER,
        None,
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::NOT_FOUND);

    let (status, marked) = call(
        &app.app,
        Method::POST,
        &format!("/v1/notifications/{notification_id}/read"),
        OWNER,
        None,
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK);
    assert_eq!(marked["is_read"], true);
    let (status, page) = call(&app.app, Method::GET, "/v1/notifications", OWNER, None).await;
    assert_eq!(status, axum::http::StatusCode::OK);
    assert_eq!(page["unread_count"], 0);

    // read-all is idempotent.
    let (status, result) = call(
        &app.app,
        Method::POST,
        "/v1/notifications/read-all",
        OWNER,
        None,
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK);
    assert_eq!(result["marked_read"], 0);
}
