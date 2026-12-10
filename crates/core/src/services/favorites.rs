//! User-scoped file favorites.
//!
//! Favorites are a small preference relation, not a permission model.
//! The service therefore proves read access through
//! `get_file_readable` before every mutation (FL-21: a grantee may
//! favorite a shared file) and only returns the caller's non-trashed
//! files.

use sqlx::FromRow;
use sqlx::Row;

use crate::config::PAGE_OVERFETCH_ROWS;
use crate::db::{Db, now_epoch_ms};
use crate::error::{AppError, AppResult};
use crate::types::{Page, SortOrder, SortedCursor};

use super::files::{
    FILE_COLUMNS, FileDto, FileRow, FolderDto, ListItem, SortKeyValue, enrich_folder_aggregates,
    get_folder_readable, list_favorite_folders, push_keyset_predicate,
};
use super::{Actor, file_snapshot, folder_snapshot};
use crate::audit::ActivityEvent;

/// Add a file to the caller's favorites. Repeating the operation is safe.
pub async fn add_favorite(db: &Db, actor: &Actor, file_id: &str) -> AppResult<()> {
    let file = super::files::get_file_readable(db, actor, file_id).await?;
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
    let file = super::files::get_file_readable(db, actor, file_id).await?;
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

/// Add a folder to the caller's favorites (FL-44). The root folder
/// cannot be favorited (`can_favorite` is false for it, so the UI
/// never offers it — this is a backstop). Repeating the operation is
/// safe. A grantee may favorite a shared folder (read access is proven
/// through `get_folder_readable`, mirroring files).
pub async fn add_favorite_folder(db: &Db, actor: &Actor, folder_id: &str) -> AppResult<()> {
    let folder = get_folder_readable(db, actor, folder_id).await?;
    if folder.parent_id.is_none() {
        return Err(AppError::validation_failed("favorite.root_folder"));
    }
    let (name, path) = folder_snapshot(db, folder_id).await?;
    let mut tx = db.pool().begin().await?;
    let inserted = sqlx::query(
        "INSERT OR IGNORE INTO favorites (user_id, folder_id, created_at) VALUES (?, ?, ?)",
    )
    .bind(&actor.user_id)
    .bind(folder_id)
    .bind(now_epoch_ms())
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if inserted != 0 {
        let mut event =
            ActivityEvent::file_action(&actor.user_id, "folder.favorited", folder_id, &folder.name);
        event.target_type = Some("folder".to_string());
        event.target_id = Some(folder_id.to_string());
        event.file_id = None;
        event.file_name_snapshot = name;
        event.file_path_snapshot = path;
        crate::audit::record(&mut tx, &event).await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Remove a folder from the caller's favorites (FL-44). Repeating the
/// operation is safe.
pub async fn remove_favorite_folder(db: &Db, actor: &Actor, folder_id: &str) -> AppResult<()> {
    let folder = get_folder_readable(db, actor, folder_id).await?;
    let (name, path) = folder_snapshot(db, folder_id).await?;
    let mut tx = db.pool().begin().await?;
    let removed = sqlx::query("DELETE FROM favorites WHERE user_id = ? AND folder_id = ?")
        .bind(&actor.user_id)
        .bind(folder_id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    if removed != 0 {
        let mut event = ActivityEvent::file_action(
            &actor.user_id,
            "folder.unfavorited",
            folder_id,
            &folder.name,
        );
        event.target_type = Some("folder".to_string());
        event.target_id = Some(folder_id.to_string());
        event.file_id = None;
        event.file_name_snapshot = name;
        event.file_path_snapshot = path;
        crate::audit::record(&mut tx, &event).await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Sort key for the favorites listing (`sort` query parameter, Phase 1
/// item 1.5). The default is `favorited_at`: the order the caller
/// favorited the files (Phase 1 item 1.13 — the previous default was
/// file creation order).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FavoriteSortKey {
    FavoritedAt,
    CreatedAt,
    UpdatedAt,
    Name,
    Size,
}

impl FavoriteSortKey {
    /// Parse the `sort` query parameter.
    pub fn parse(value: &str) -> AppResult<Self> {
        match value {
            "favorited_at" => Ok(Self::FavoritedAt),
            "created_at" => Ok(Self::CreatedAt),
            "updated_at" => Ok(Self::UpdatedAt),
            "name" => Ok(Self::Name),
            "size" => Ok(Self::Size),
            _ => Err(AppError::validation_failed("list.invalid_sort")),
        }
    }

    /// The sort-key column (a static fragment; the caller picks it,
    /// never the client).
    fn column(&self) -> &'static str {
        match self {
            Self::FavoritedAt => "fav.created_at",
            Self::CreatedAt => "f.created_at",
            Self::UpdatedAt => "f.updated_at",
            Self::Name => "f.name",
            Self::Size => "COALESCE(v.size_bytes, 0)",
        }
    }

    /// The sort-key value of a decoded cursor for this sort key.
    fn cursor_key(&self, cursor: &SortedCursor) -> AppResult<SortKeyValue> {
        match self {
            Self::Name => Ok(SortKeyValue::Text(cursor.key_str()?.to_string())),
            _ => Ok(SortKeyValue::Num(cursor.key_i64()?)),
        }
    }

    /// The sort-key value of one file row, for the next-page token.
    fn row_key(&self, file: &FileDto, favorited_at: i64) -> SortKeyValue {
        match self {
            Self::FavoritedAt => SortKeyValue::Num(favorited_at),
            Self::CreatedAt => SortKeyValue::Num(file.created_at),
            Self::UpdatedAt => SortKeyValue::Num(file.updated_at),
            Self::Name => SortKeyValue::Text(file.name.clone()),
            Self::Size => SortKeyValue::Num(file.size_bytes.unwrap_or(0)),
        }
    }
}

/// Cursor-paginated list of the caller's live favorite files, ordered
/// by `sort` (default: when the caller favorited them, newest first).
/// Every returned file has `is_favorite: true`.
pub async fn list_favorites(
    db: &Db,
    actor: &Actor,
    page_size: u32,
    sort: FavoriteSortKey,
    order: SortOrder,
    cursor: Option<SortedCursor>,
) -> AppResult<Page<ListItem>> {
    let fetch = i64::from(page_size) + PAGE_OVERFETCH_ROWS;
    let column = sort.column();
    let mut query = sqlx::QueryBuilder::new("SELECT ");
    query.push(FILE_COLUMNS);
    query.push(", fav.created_at AS favorited_at");
    query.push(" FROM favorites fav JOIN files f ON f.id = fav.file_id ");
    query.push("LEFT JOIN versions v ON v.id = f.current_version_id WHERE fav.user_id = ");
    query.push_bind(&actor.user_id);
    query.push(" AND f.is_deleted = 0");
    if let Some(cursor) = &cursor {
        let key = sort.cursor_key(cursor)?;
        push_keyset_predicate(&mut query, column, "f.id", order, &key, &cursor.id);
    }
    query.push(" ORDER BY ");
    query.push(column);
    query.push(" ");
    query.push(order.sql());
    query.push(", f.id ");
    query.push(order.sql());
    query.push(" LIMIT ");
    query.push_bind(fetch);
    // The favorite's own `created_at` rides alongside the file row so
    // the next-page token can use it as the sort key. Decoded by hand
    // (`FromRow::from_row` for the file columns, `try_get` for the
    // extra column) rather than a flattened struct.
    let raw_rows = query.build().fetch_all(db.pool()).await?;
    let mut rows: Vec<(FileDto, i64)> = Vec::with_capacity(raw_rows.len());
    for row in &raw_rows {
        let file = FileRow::from_row(row)?;
        let favorited_at: i64 = row.try_get("favorited_at")?;
        rows.push((FileDto::from(file), favorited_at));
    }
    let has_more = rows.len() > page_size as usize;
    rows.truncate(page_size as usize);
    let next_page_token = if has_more {
        rows.last().map(|(file, favorited_at)| {
            let key = sort.row_key(file, *favorited_at);
            let value = match &key {
                SortKeyValue::Num(value) => serde_json::json!(value),
                SortKeyValue::Text(value) => serde_json::json!(value),
            };
            SortedCursor {
                key: value,
                id: file.id.clone(),
            }
            .encode()
        })
    } else {
        None
    };
    // Unread comment counts (FL-10c), one grouped query for the page.
    let mut file_rows: Vec<(FileDto, i64)> = rows;
    let mut file_dtos: Vec<FileDto> = file_rows.iter().map(|(file, _)| file.clone()).collect();
    super::files::enrich_file_unread_counts(db, &actor.user_id, &mut file_dtos).await?;
    for (index, file) in file_dtos.iter().enumerate() {
        file_rows[index].0.unread_comment_count = file.unread_comment_count;
        file_rows[index].0.is_favorite = true;
    }
    // Folder favorites (FL-44): first page of the default
    // `favorited_at` sort only. Folders are ADDITIVE — they interleave
    // by favorited_at without displacing files — so the file cursor
    // stays exact: truncating the merged page to `page_size` would
    // silently drop files from the listing (they sit before the
    // next-page token). Subsequent pages are files-only, and other
    // sorts stay files-only (the folder arm is ordered by favorited_at).
    let mut merged: Vec<(i64, ListItem)> = Vec::with_capacity(file_rows.len());
    for (file, favorited_at) in file_rows {
        merged.push((favorited_at, ListItem::File(Box::new(file))));
    }
    if cursor.is_none() && sort == FavoriteSortKey::FavoritedAt {
        let mut folders =
            list_favorite_folders(db, actor, i64::from(page_size) + PAGE_OVERFETCH_ROWS).await?;
        // Aggregates are per-owner: enrich each owner group separately
        // (a granted folder's subtree sums belong to its owner).
        let mut owners: Vec<String> = folders
            .iter()
            .map(|(folder, _)| folder.owner_id.clone())
            .collect();
        owners.sort();
        owners.dedup();
        for owner in owners {
            let mut group: Vec<FolderDto> = folders
                .iter()
                .filter(|(folder, _)| folder.owner_id == owner)
                .map(|(folder, _)| folder.clone())
                .collect();
            enrich_folder_aggregates(db, &owner, &mut group, false).await?;
            for dto in group {
                if let Some(slot) = folders.iter_mut().find(|(folder, _)| folder.id == dto.id) {
                    slot.0.child_count = dto.child_count;
                    slot.0.size_bytes = dto.size_bytes;
                }
            }
        }
        for (mut folder, favorited_at) in folders {
            folder.is_favorite = true;
            merged.push((favorited_at, ListItem::Folder(folder)));
        }
        match order {
            SortOrder::Desc => merged.sort_by_key(|a| std::cmp::Reverse(a.0)),
            SortOrder::Asc => merged.sort_by_key(|a| a.0),
        }
    }
    let mut items: Vec<ListItem> = merged.into_iter().map(|(_, item)| item).collect();
    // Grant capabilities (FL-21): a favorite of a shared file shows
    // the grant capabilities, not the owner's.
    let subtree_roles = if actor.is_admin {
        std::collections::HashMap::new()
    } else {
        super::grants::granted_subtree_roles(db, &actor.user_id).await?
    };
    super::files::apply_grant_capabilities(db, actor, &mut items, &subtree_roles, None).await?;
    Ok(Page {
        items,
        next_page_token,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn favorite_sort_key_parses_known_keys_only() {
        assert_eq!(
            FavoriteSortKey::parse("favorited_at").expect("favorited_at"),
            FavoriteSortKey::FavoritedAt
        );
        assert_eq!(
            FavoriteSortKey::parse("created_at").expect("created_at"),
            FavoriteSortKey::CreatedAt
        );
        assert_eq!(
            FavoriteSortKey::parse("updated_at").expect("updated_at"),
            FavoriteSortKey::UpdatedAt
        );
        assert_eq!(
            FavoriteSortKey::parse("name").expect("name"),
            FavoriteSortKey::Name
        );
        assert_eq!(
            FavoriteSortKey::parse("size").expect("size"),
            FavoriteSortKey::Size
        );
        assert!(FavoriteSortKey::parse("rank").is_err());
        assert!(FavoriteSortKey::parse("").is_err());
    }
}
