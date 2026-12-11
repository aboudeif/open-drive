//! User-created music playlists (review-fix round, item 7e).
//!
//! A playlist is a minimal ordered collection of files owned by one
//! user: `playlists` + `playlist_items` (migration 0032). There is
//! no other playlist semantics — no sharing, no collaborative
//! editing, no smart rules, no playback state. The Music "Playlists"
//! chip lists the caller's playlists; opening one lists its files.
//! Only audio files may be added (a playlist is a music collection).

use serde::{Deserialize, Serialize};

use crate::config::DISPLAY_NAME_MAX_CHARS;
use crate::db::{Db, now_epoch_ms};
use crate::error::{AppError, AppResult};
use crate::types::Id;

use super::Actor;
use super::files::{FileDto, get_file_readable};

/// One playlist, as the API returns it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlaylistDto {
    pub id: String,
    pub name: String,
    pub created_at_ms: i64,
    /// Number of files in the playlist.
    pub file_count: i64,
}

/// One playlist with its files, as `GET /playlists/{id}` returns it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlaylistDetailDto {
    pub id: String,
    pub name: String,
    pub created_at_ms: i64,
    pub files: Vec<FileDto>,
}

/// Validate a playlist name: 1–100 characters, non-blank.
fn validate_name(name: &str) -> AppResult<()> {
    let chars = name.chars().count();
    if chars == 0 || chars > DISPLAY_NAME_MAX_CHARS || name.trim().is_empty() {
        return Err(AppError::validation_failed("playlist.invalid_name"));
    }
    Ok(())
}

/// Load a playlist owned by `actor`. `NotFound` when it does not
/// exist or belongs to someone else (no existence oracle).
async fn get_playlist_row(db: &Db, actor: &Actor, playlist_id: &str) -> AppResult<PlaylistDto> {
    #[derive(Debug, sqlx::FromRow)]
    struct Row {
        id: String,
        name: String,
        created_at: i64,
        file_count: i64,
    }
    let row: Option<Row> = sqlx::query_as(
        "SELECT p.id, p.name, p.created_at, \
         (SELECT COUNT(*) FROM playlist_items pi WHERE pi.playlist_id = p.id) AS file_count \
         FROM playlists p WHERE p.id = ? AND p.owner_id = ?",
    )
    .bind(playlist_id)
    .bind(&actor.user_id)
    .fetch_optional(db.pool())
    .await?;
    let row = row.ok_or(AppError::NotFound)?;
    Ok(PlaylistDto {
        id: row.id,
        name: row.name,
        created_at_ms: row.created_at,
        file_count: row.file_count,
    })
}

/// List the caller's playlists, newest first.
pub async fn list_playlists(db: &Db, actor: &Actor) -> AppResult<Vec<PlaylistDto>> {
    #[derive(Debug, sqlx::FromRow)]
    struct Row {
        id: String,
        name: String,
        created_at: i64,
        file_count: i64,
    }
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT p.id, p.name, p.created_at, \
         (SELECT COUNT(*) FROM playlist_items pi WHERE pi.playlist_id = p.id) AS file_count \
         FROM playlists p WHERE p.owner_id = ? ORDER BY p.created_at DESC, p.id DESC",
    )
    .bind(&actor.user_id)
    .fetch_all(db.pool())
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| PlaylistDto {
            id: row.id,
            name: row.name,
            created_at_ms: row.created_at,
            file_count: row.file_count,
        })
        .collect())
}

/// Create a playlist for the caller.
pub async fn create_playlist(db: &Db, actor: &Actor, name: &str) -> AppResult<PlaylistDto> {
    validate_name(name)?;
    let id = Id::new().to_string();
    sqlx::query("INSERT INTO playlists (id, owner_id, name, created_at) VALUES (?, ?, ?, ?)")
        .bind(&id)
        .bind(&actor.user_id)
        .bind(name)
        .bind(now_epoch_ms())
        .execute(db.pool())
        .await?;
    get_playlist_row(db, actor, &id).await
}

/// Delete a playlist (its items cascade). `NotFound` when it does
/// not exist or belongs to someone else.
pub async fn delete_playlist(db: &Db, actor: &Actor, playlist_id: &str) -> AppResult<()> {
    let changed = sqlx::query("DELETE FROM playlists WHERE id = ? AND owner_id = ?")
        .bind(playlist_id)
        .bind(&actor.user_id)
        .execute(db.pool())
        .await?
        .rows_affected();
    if changed == 0 {
        return Err(AppError::NotFound);
    }
    Ok(())
}

/// One playlist with its files, in playlist order.
pub async fn get_playlist(
    db: &Db,
    actor: &Actor,
    playlist_id: &str,
) -> AppResult<PlaylistDetailDto> {
    let playlist = get_playlist_row(db, actor, playlist_id).await?;
    let file_ids: Vec<String> = sqlx::query_scalar(
        "SELECT file_id FROM playlist_items WHERE playlist_id = ? ORDER BY position ASC, file_id ASC",
    )
    .bind(playlist_id)
    .fetch_all(db.pool())
    .await?;
    let mut files = Vec::with_capacity(file_ids.len());
    for file_id in file_ids {
        // A file deleted after being added is skipped: its item row
        // cascades on permanent delete, and a trashed file is not
        // readable (`get_file_readable` answers `NotFound` for it).
        if let Ok(file) = get_file_readable(db, actor, &file_id).await {
            files.push(file);
        }
    }
    Ok(PlaylistDetailDto {
        id: playlist.id,
        name: playlist.name,
        created_at_ms: playlist.created_at_ms,
        files,
    })
}

/// Add a file to a playlist (idempotent: adding a file that is
/// already in the playlist keeps its original position). The file
/// must be an audio file the caller can read — a playlist is a music
/// collection. `NotFound` when the playlist does not exist or belongs
/// to someone else.
pub async fn add_file_to_playlist(
    db: &Db,
    actor: &Actor,
    playlist_id: &str,
    file_id: &str,
) -> AppResult<PlaylistDto> {
    let playlist = get_playlist_row(db, actor, playlist_id).await?;
    let file = get_file_readable(db, actor, file_id).await?;
    if file.category != "audio" {
        return Err(AppError::validation_failed("playlist.file_not_audio"));
    }
    let next_position: Option<i64> =
        sqlx::query_scalar("SELECT MAX(position) FROM playlist_items WHERE playlist_id = ?")
            .bind(playlist_id)
            .fetch_one(db.pool())
            .await?;
    let position = next_position.map(|value| value + 1).unwrap_or(0);
    sqlx::query(
        "INSERT INTO playlist_items (playlist_id, file_id, position) VALUES (?, ?, ?) \
         ON CONFLICT(playlist_id, file_id) DO NOTHING",
    )
    .bind(playlist_id)
    .bind(file_id)
    .bind(position)
    .execute(db.pool())
    .await?;
    get_playlist_row(db, actor, &playlist.id).await
}

/// Remove a file from a playlist. Removing a file that is not in the
/// playlist is a no-op success (the end state is what was asked for).
pub async fn remove_file_from_playlist(
    db: &Db,
    actor: &Actor,
    playlist_id: &str,
    file_id: &str,
) -> AppResult<PlaylistDto> {
    let playlist = get_playlist_row(db, actor, playlist_id).await?;
    sqlx::query("DELETE FROM playlist_items WHERE playlist_id = ? AND file_id = ?")
        .bind(playlist_id)
        .bind(file_id)
        .execute(db.pool())
        .await?;
    get_playlist_row(db, actor, &playlist.id).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::now_epoch_ms;
    use sqlx::SqlitePool;

    const TEST_USER_ID: &str = "user-test-1";
    const TEST_USER_EMAIL: &str = "test@example.invalid";
    const TEST_FOLDER_ID: &str = "folder-test-1";

    async fn test_db() -> Db {
        let pool = SqlitePool::connect("sqlite::memory:")
            .await
            .expect("in-memory pool");
        sqlx::migrate!("../../migrations")
            .run(&pool)
            .await
            .expect("migrations must apply");
        Db::from_pool(pool)
    }

    async fn seed_user_folder_and_audio(db: &Db) {
        let now_ms = now_epoch_ms();
        sqlx::query(
            "INSERT INTO users (id, email, password_hash, display_name, created_at, updated_at) \
             VALUES (?, ?, 'x', 'Test', ?, ?)",
        )
        .bind(TEST_USER_ID)
        .bind(TEST_USER_EMAIL)
        .bind(now_ms)
        .bind(now_ms)
        .execute(db.pool())
        .await
        .expect("seed user");
        sqlx::query(
            "INSERT INTO folders (id, parent_id, owner_id, name, created_at, updated_at) \
             VALUES (?, NULL, ?, 'Drive', ?, ?)",
        )
        .bind(TEST_FOLDER_ID)
        .bind(TEST_USER_ID)
        .bind(now_ms)
        .bind(now_ms)
        .execute(db.pool())
        .await
        .expect("seed folder");
        for (file_id, name, category) in [
            ("song-1", "a.mp3", "audio"),
            ("song-2", "b.mp3", "audio"),
            ("pic-1", "c.jpg", "image"),
        ] {
            sqlx::query(
                "INSERT INTO files (id, folder_id, owner_id, name, category, created_at, updated_at) \
                 VALUES (?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(file_id)
            .bind(TEST_FOLDER_ID)
            .bind(TEST_USER_ID)
            .bind(name)
            .bind(category)
            .bind(now_ms)
            .bind(now_ms)
            .execute(db.pool())
            .await
            .expect("seed file");
        }
    }

    fn actor() -> Actor {
        Actor::new(TEST_USER_ID, false)
    }

    #[tokio::test]
    async fn playlist_crud_and_membership() {
        let db = test_db().await;
        seed_user_folder_and_audio(&db).await;
        let actor = actor();
        assert!(create_playlist(&db, &actor, "").await.is_err());
        assert!(
            create_playlist(&db, &actor, &"x".repeat(101))
                .await
                .is_err()
        );
        let playlist = create_playlist(&db, &actor, "Road trip")
            .await
            .expect("create");
        assert_eq!(playlist.file_count, 0);
        // A non-audio file cannot join a playlist.
        let err = add_file_to_playlist(&db, &actor, &playlist.id, "pic-1")
            .await
            .expect_err("image must be refused");
        assert_eq!(err.message_key(), "playlist.file_not_audio");
        // Adding is idempotent: the second add keeps one row.
        let playlist = add_file_to_playlist(&db, &actor, &playlist.id, "song-1")
            .await
            .expect("add");
        assert_eq!(playlist.file_count, 1);
        let playlist = add_file_to_playlist(&db, &actor, &playlist.id, "song-1")
            .await
            .expect("re-add");
        assert_eq!(playlist.file_count, 1);
        let playlist = add_file_to_playlist(&db, &actor, &playlist.id, "song-2")
            .await
            .expect("add second");
        assert_eq!(playlist.file_count, 2);
        let detail = get_playlist(&db, &actor, &playlist.id)
            .await
            .expect("detail");
        assert_eq!(detail.files.len(), 2);
        assert_eq!(detail.files[0].id, "song-1");
        assert_eq!(detail.files[1].id, "song-2");
        let listed = list_playlists(&db, &actor).await.expect("list");
        assert_eq!(listed.len(), 1);
        // Removal and delete.
        let playlist = remove_file_from_playlist(&db, &actor, &playlist.id, "song-1")
            .await
            .expect("remove");
        assert_eq!(playlist.file_count, 1);
        delete_playlist(&db, &actor, &playlist.id)
            .await
            .expect("delete");
        assert!(get_playlist(&db, &actor, &playlist.id).await.is_err());
        assert_eq!(list_playlists(&db, &actor).await.expect("list").len(), 0);
    }
}
