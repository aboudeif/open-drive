//! Favorites are user-scoped, idempotent and backed by live file access.

mod common;

use axum::http::{Method, StatusCode};
use common::{call, count_events, seed_fixture, test_app};

const OWNER: Option<(&str, bool)> = Some(("user-owner", false));
const OTHER: Option<(&str, bool)> = Some(("user-other", false));

#[tokio::test]
async fn favorite_lifecycle_is_idempotent_and_private() {
    let app = test_app().await;
    seed_fixture(&app.db).await;

    let (status, body) = call(
        &app.app,
        Method::PUT,
        "/v1/files/file-1/favorite",
        OWNER,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["is_favorite"], true);

    // A replay neither fails nor writes a duplicate activity event.
    let (status, _) = call(
        &app.app,
        Method::PUT,
        "/v1/files/file-1/favorite",
        OWNER,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        count_events(&app.db, "file.favorited", Some("file-1")).await,
        1
    );

    let (status, page) = call(&app.app, Method::GET, "/v1/favorites", OWNER, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(page["items"].as_array().expect("items").len(), 1);
    assert_eq!(page["items"][0]["id"], "file-1");

    // Another user cannot use the endpoint as an object-id probe.
    let (status, _) = call(
        &app.app,
        Method::PUT,
        "/v1/files/file-1/favorite",
        OTHER,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, body) = call(
        &app.app,
        Method::DELETE,
        "/v1/files/file-1/favorite",
        OWNER,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["is_favorite"], false);
    assert_eq!(
        count_events(&app.db, "file.unfavorited", Some("file-1")).await,
        1
    );

    let (status, page) = call(&app.app, Method::GET, "/v1/favorites", OWNER, None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(page["items"].as_array().expect("items").is_empty());
}
