//! User-scoped file favorites.
//!
//! Favorites are a small preference relation, not a permission model.
//! The service therefore proves access through `get_file` before every
//! mutation and only returns the caller's non-trashed files.

use crate::db::{Db, now_epoch_ms};
use crate::error::AppResult;
use crate::types::{Cursor, Page, PageParams};

use super::files::{FILE_COLUMNS, FileDto, FileRow, ListItem};
use super::{Actor, file_snapshot};
use crate::audit::ActivityEvent;

/// Add a file to the caller's favorites. Repeating the operation is safe.
pub async fn add_favorite(db: &Db, actor: &Actor, file_id: &str) -> AppResult<()> {
    let file = super::files::get_file(db, actor, file_id).await?;
    let (name, path) = file_snapshot(db, file_id).await?;
    let mut tx = db.pool().begin().await?;
    let inserted = sqlx::query(
        "INSERT OR IGNORE INTO favorites (user_id, file_id, created_at) VALUES (?, ?, ?)",
    )
    .bind(&actor.user_id)
    .bind(file_id)
    .bind(now_epoch_ms())
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if inserted != 0 {
        let mut event =
            ActivityEvent::file_action(&actor.user_id, "file.favorited", file_id, &file.name);
        event.file_name_snapshot = name;
        event.file_path_snapshot = path;
        crate::audit::record(&mut tx, &event).await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Remove a file from the caller's favorites. Repeating the operation is safe.
pub async fn remove_favorite(db: &Db, actor: &Actor, file_id: &str) -> AppResult<()> {
    let file = super::files::get_file(db, actor, file_id).await?;
    let (name, path) = file_snapshot(db, file_id).await?;
    let mut tx = db.pool().begin().await?;
    let removed = sqlx::query("DELETE FROM favorites WHERE user_id = ? AND file_id = ?")
        .bind(&actor.user_id)
        .bind(file_id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    if removed != 0 {
        let mut event =
            ActivityEvent::file_action(&actor.user_id, "file.unfavorited", file_id, &file.name);
        event.file_name_snapshot = name;
        event.file_path_snapshot = path;
        crate::audit::record(&mut tx, &event).await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Cursor-paginated list of the caller's live favorite files.
pub async fn list_favorites(
    db: &Db,
    actor: &Actor,
    page: &PageParams,
) -> AppResult<Page<ListItem>> {
    let page_size = page.page_size();
    let cursor = page.cursor()?;
    let mut query = sqlx::QueryBuilder::new("SELECT ");
    query.push(FILE_COLUMNS);
    query.push(" FROM favorites fav JOIN files f ON f.id = fav.file_id ");
    query.push("LEFT JOIN versions v ON v.id = f.current_version_id WHERE fav.user_id = ");
    query.push_bind(&actor.user_id);
    query.push(" AND f.is_deleted = 0");
    if let Some(cursor) = &cursor {
        query.push(" AND (f.created_at < ");
        query.push_bind(cursor.created_at_ms);
        query.push(" OR (f.created_at = ");
        query.push_bind(cursor.created_at_ms);
        query.push(" AND f.id < ");
        query.push_bind(&cursor.id);
        query.push("))");
    }
    query.push(" ORDER BY f.created_at DESC, f.id DESC LIMIT ");
    query.push_bind(i64::from(page_size) + 1);
    let mut rows: Vec<FileDto> = query
        .build_query_as::<FileRow>()
        .fetch_all(db.pool())
        .await?
        .into_iter()
        .map(FileDto::from)
        .collect();
    let has_more = rows.len() > page_size as usize;
    rows.truncate(page_size as usize);
    let next_page_token = if has_more {
        rows.last().map(|file| {
            Cursor {
                created_at_ms: file.created_at,
                id: file.id.clone(),
            }
            .encode()
        })
    } else {
        None
    };
    Ok(Page {
        items: rows
            .into_iter()
            .map(|file| ListItem::File(Box::new(FileDto::from(file))))
            .collect(),
        next_page_token,
    })
}
