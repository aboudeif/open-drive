//! User-scoped file favorites.
//!
//! Favorites are a small preference relation, not a permission model.
//! The service therefore proves access through `get_file` before every
//! mutation and only returns the caller's non-trashed files.

use sqlx::FromRow;
use sqlx::Row;

use crate::config::PAGE_OVERFETCH_ROWS;
use crate::db::{Db, now_epoch_ms};
use crate::error::{AppError, AppResult};
use crate::types::{Page, SortOrder, SortedCursor};

use super::files::{FILE_COLUMNS, FileDto, FileRow, ListItem, SortKeyValue, push_keyset_predicate};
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
    Ok(Page {
        items: rows
            .into_iter()
            .map(|(mut file, _)| {
                file.is_favorite = true;
                ListItem::File(Box::new(file))
            })
            .collect(),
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
