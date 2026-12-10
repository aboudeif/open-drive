//! Versioning service (doc 03 §6 step 3.5; doc 02 FR-V1–V6, FR-F6).
//!
//! Versions are immutable pointers to blobs. Restoring a version creates
//! a *new* version pointing at the old blob (history is never rewritten).
//! Retention keeps the last [`VERSION_RETENTION_COUNT`] versions per file
//! (decision D2, count rule only); the retention job soft-deletes expired
//! versions and decrements refcounts, and the GC job deletes blobs at
//! `ref_count` 0 (FR-V3, FR-V2). Quotas count current versions only;
//! version storage is counted separately and shown (FR-V4).

use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::audit::ActivityEvent;
use crate::config::{PAGE_OVERFETCH_ROWS, VERSION_RETENTION_COUNT};
use crate::db::{Db, now_epoch_ms};
use crate::error::{AppError, AppResult};
use crate::jobs::{Job, JobHandler, JobKind};
use crate::storage::BlobStore;
use crate::types::{Cursor, Id, Page, PageParams, SortOrder};

use super::{Actor, RequestMeta, file_snapshot};

/// One version row, as returned by the API.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VersionDto {
    pub id: String,
    pub file_id: String,
    pub version: i64,
    pub blob_hash: String,
    pub size_bytes: i64,
    pub created_by: Option<String>,
    pub created_at: i64,
    /// `true` for a delete-marker version (FR-F6 trash marker).
    pub is_delete_marker: bool,
}

#[derive(Debug, sqlx::FromRow)]
struct VersionRow {
    id: String,
    file_id: String,
    version: i64,
    blob_hash: String,
    size_bytes: i64,
    created_by: Option<String>,
    created_at: i64,
    is_delete_marker: i64,
}

impl From<VersionRow> for VersionDto {
    fn from(row: VersionRow) -> Self {
        Self {
            id: row.id,
            file_id: row.file_id,
            version: row.version,
            blob_hash: row.blob_hash,
            size_bytes: row.size_bytes,
            created_by: row.created_by,
            created_at: row.created_at,
            is_delete_marker: row.is_delete_marker != 0,
        }
    }
}

/// List a file's versions (FR-V1), in the requested `order` (default:
/// newest first). Cursor pagination over the version number: the opaque
/// token reuses the foundation [`Cursor`] with its `t` field carrying
/// the version number (versions are created strictly in version order,
/// so `version` is the stable order; `created_at` ties would make a
/// timestamp cursor unreliable here). The sort key is always `version`
/// (the route rejects any other `sort` value).
pub async fn list_versions(
    db: &Db,
    actor: &Actor,
    file_id: &str,
    page: &PageParams,
    order: SortOrder,
) -> AppResult<Page<VersionDto>> {
    // The file must exist and belong to the actor — including trashed
    // files, whose history stays readable (FR-L5).
    let file = super::files::get_file_any_state(db.pool(), &actor.user_id, file_id)
        .await?
        .ok_or(AppError::NotFound)?;
    let _ = file;
    let page_size = page.page_size();
    let fetch = i64::from(page_size) + PAGE_OVERFETCH_ROWS;
    let after_version: Option<i64> = match page.cursor()? {
        Some(cursor) => Some(cursor.created_at_ms),
        None => None,
    };
    let mut query = sqlx::QueryBuilder::new("SELECT * FROM versions WHERE file_id = ");
    query.push_bind(file_id);
    if let Some(after) = after_version {
        query.push(" AND version ");
        query.push(order.keyset_op());
        query.push(" ");
        query.push_bind(after);
    }
    query.push(" ORDER BY version ");
    query.push(order.sql());
    query.push(" LIMIT ");
    query.push_bind(fetch);
    let rows: Vec<VersionRow> = query.build_query_as().fetch_all(db.pool()).await?;
    let has_more = rows.len() > page_size as usize;
    let items: Vec<VersionDto> = rows
        .into_iter()
        .take(page_size as usize)
        .map(VersionDto::from)
        .collect();
    let next_page_token = if has_more {
        items.last().map(|item| {
            Cursor {
                created_at_ms: item.version,
                id: file_id.to_string(),
            }
            .encode()
        })
    } else {
        None
    };
    Ok(Page {
        items,
        next_page_token,
    })
}

/// Restore an old version (FR-V1): creates a new version pointing at the
/// old blob (refcount +1) and makes it current. Restoring a version of a
/// trashed file also un-trashes the file. A delete-marker version can
/// never be restored (it is not content).
pub async fn restore_version(
    db: &Db,
    actor: &Actor,
    meta: &RequestMeta,
    file_id: &str,
    version_id: &str,
) -> AppResult<VersionDto> {
    // A trashed file is restorable through its versions too, so the
    // existence check must see trashed rows.
    let file = super::files::get_file_any_state(db.pool(), &actor.user_id, file_id)
        .await?
        .ok_or(AppError::NotFound)?;
    let _ = file;
    let target: Option<VersionRow> =
        sqlx::query_as("SELECT * FROM versions WHERE id = ? AND file_id = ?")
            .bind(version_id)
            .bind(file_id)
            .fetch_optional(db.pool())
            .await?;
    let target = target.ok_or(AppError::NotFound)?;
    if target.is_delete_marker != 0 {
        return Err(AppError::validation_failed("version.is_delete_marker"));
    }
    let now_ms = now_epoch_ms();
    // Snapshot BEFORE opening the transaction (see `files::create_folder`):
    // the snapshot reads `files` through the pool while the transaction
    // below writes it. Restore changes neither the name nor the path.
    let (name_snapshot, path_snapshot) = file_snapshot(db, file_id).await?;
    let mut tx = db.pool().begin().await?;
    let next_version: i64 =
        sqlx::query_scalar("SELECT COALESCE(MAX(version), 0) + 1 FROM versions WHERE file_id = ?")
            .bind(file_id)
            .fetch_one(&mut *tx)
            .await?;
    let new_id = Id::new().to_string();
    sqlx::query(
        "INSERT INTO versions (id, file_id, version, owner_id, blob_hash, size_bytes, created_by, created_at, is_delete_marker) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, 0)",
    )
    .bind(&new_id)
    .bind(file_id)
    .bind(next_version)
    .bind(&actor.user_id)
    .bind(&target.blob_hash)
    .bind(target.size_bytes)
    .bind(&actor.user_id)
    .bind(now_ms)
    .execute(&mut *tx)
    .await?;
    // The restored version costs one refcount on the actor's own blob
    // row (the file belongs to the actor — `get_file_any_state`
    // enforces ownership).
    sqlx::query("UPDATE blobs SET ref_count = ref_count + 1 WHERE hash = ? AND owner_id = ?")
        .bind(&target.blob_hash)
        .bind(&actor.user_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "UPDATE files SET current_version_id = ?, is_deleted = 0, deleted_at = NULL, updated_at = ? \
         WHERE id = ?",
    )
    .bind(&new_id)
    .bind(now_ms)
    .bind(file_id)
    .execute(&mut *tx)
    .await?;
    let mut event = ActivityEvent::file_action(
        &actor.user_id,
        "file.version_restored",
        file_id,
        name_snapshot.as_deref().unwrap_or(""),
    );
    event.file_name_snapshot = name_snapshot;
    event.file_path_snapshot = path_snapshot;
    event.version_id = Some(new_id.clone());
    event.details = json!({"restored_version": target.version, "new_version": next_version});
    event.actor_ip = meta.actor_ip.clone();
    event.user_agent = meta.user_agent.clone();
    event.correlation_id = Some(
        meta.correlation_id
            .clone()
            .unwrap_or_else(|| Id::new().to_string()),
    );
    crate::audit::record(&mut tx, &event).await?;
    tx.commit().await?;
    Ok(VersionDto {
        id: new_id,
        file_id: file_id.to_string(),
        version: next_version,
        blob_hash: target.blob_hash,
        size_bytes: target.size_bytes,
        created_by: Some(actor.user_id.clone()),
        created_at: now_ms,
        is_delete_marker: false,
    })
}

/// Pure retention rule (FR-V3, D2 count rule): given a file's versions
/// as `(version, is_current)`, return the version numbers to prune.
/// Keeps the newest [`VERSION_RETENTION_COUNT`] versions; the current
/// version is never pruned even if it is somehow not among the newest.
/// Unit-tested below without a database.
pub fn versions_to_prune(versions: &[(i64, bool)], keep: u32) -> Vec<i64> {
    let mut sorted: Vec<(i64, bool)> = versions.to_vec();
    sorted.sort_by_key(|a| std::cmp::Reverse(a.0));
    sorted
        .into_iter()
        .skip(keep as usize)
        .filter(|(_, is_current)| !is_current)
        .map(|(version, _)| version)
        .collect()
}

/// Outcome of one retention / GC run.
#[derive(Debug, Clone, Default, Serialize)]
pub struct PruneStats {
    pub files_scanned: u64,
    pub versions_pruned: u64,
    pub refcounts_decremented: u64,
}

/// Outcome of one blob-GC run.
#[derive(Debug, Clone, Default, Serialize)]
pub struct GcStats {
    pub blobs_deleted: u64,
    pub blob_rows_deleted: u64,
}

/// Prune expired versions (FR-V3): for one file, or for all files when
/// `file_id` is `None`. Keeps the newest [`VERSION_RETENTION_COUNT`]
/// versions per file, never the current one; pruned versions decrement
/// their blob refcounts (GC removes the orphaned blobs later).
pub async fn prune_expired_versions(db: &Db, file_id: Option<&str>) -> AppResult<PruneStats> {
    let file_ids: Vec<String> = match file_id {
        Some(id) => vec![id.to_string()],
        None => {
            let rows: Vec<(String,)> = sqlx::query_as("SELECT DISTINCT file_id FROM versions")
                .fetch_all(db.pool())
                .await?;
            rows.into_iter().map(|row| row.0).collect()
        }
    };
    let mut stats = PruneStats {
        files_scanned: file_ids.len() as u64,
        ..PruneStats::default()
    };
    for file_id in &file_ids {
        let current_id: Option<Option<String>> =
            sqlx::query_scalar("SELECT current_version_id FROM files WHERE id = ?")
                .bind(file_id)
                .fetch_optional(db.pool())
                .await?;
        let current_id = current_id.flatten();
        let versions: Vec<(i64, String, bool)> = sqlx::query_as(
            "SELECT version, id, (id IS ?) FROM versions WHERE file_id = ? ORDER BY version DESC",
        )
        .bind(&current_id)
        .bind(file_id)
        .fetch_all(db.pool())
        .await?;
        let view: Vec<(i64, bool)> = versions
            .iter()
            .map(|(version, _, is_current)| (*version, *is_current))
            .collect();
        let doomed = versions_to_prune(&view, VERSION_RETENTION_COUNT);
        if doomed.is_empty() {
            continue;
        }
        let mut tx = db.pool().begin().await?;
        // The decrement is scoped to the file owner's blob row: the
        // pruned version belonged to this file's owner, and another
        // user's row for the same hash must never lose a reference.
        let owner_id: Option<String> =
            sqlx::query_scalar("SELECT owner_id FROM files WHERE id = ?")
                .bind(file_id)
                .fetch_optional(&mut *tx)
                .await?;
        let Some(owner_id) = owner_id else {
            tx.rollback().await?;
            continue;
        };
        for version in doomed {
            let row: Option<(String, String)> = sqlx::query_as(
                "SELECT id, blob_hash FROM versions WHERE file_id = ? AND version = ?",
            )
            .bind(file_id)
            .bind(version)
            .fetch_optional(&mut *tx)
            .await?;
            let Some((version_id, blob_hash)) = row else {
                continue;
            };
            sqlx::query("DELETE FROM versions WHERE id = ?")
                .bind(&version_id)
                .execute(&mut *tx)
                .await?;
            sqlx::query(
                "UPDATE blobs SET ref_count = ref_count - 1 WHERE hash = ? AND owner_id = ?",
            )
            .bind(&blob_hash)
            .bind(&owner_id)
            .execute(&mut *tx)
            .await?;
            stats.versions_pruned += 1;
            stats.refcounts_decremented += 1;
        }
        tx.commit().await?;
    }
    Ok(stats)
}

/// Delete blobs at `ref_count` 0 (FR-V2): removes the blob-store object
/// and the `blobs` row. Blobs still referenced are never touched.
/// Dedup is per-user, so the same hash can have one row per owner: the
/// row is deleted when its owner's refcount hits 0, but the physical
/// object is deleted only once NO owner's row references the hash at
/// all — otherwise deleting one user's last reference would break
/// another user's downloads.
pub async fn gc_blobs(db: &Db, blobs: &impl BlobStore) -> AppResult<GcStats> {
    let rows: Vec<(String, String)> =
        sqlx::query_as("SELECT owner_id, hash FROM blobs WHERE ref_count <= 0")
            .fetch_all(db.pool())
            .await?;
    let mut stats = GcStats::default();
    for (owner_id, hash) in rows {
        // The row delete comes first, so a crash between the two steps
        // leaves an orphaned object for the next run (and the
        // cross-owner check below), never a referenced-but-missing blob.
        let deleted =
            sqlx::query("DELETE FROM blobs WHERE owner_id = ? AND hash = ? AND ref_count <= 0")
                .bind(&owner_id)
                .bind(&hash)
                .execute(db.pool())
                .await?
                .rows_affected();
        stats.blob_rows_deleted += deleted;
        if deleted == 0 {
            continue;
        }
        let remaining: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM blobs WHERE hash = ?")
            .bind(&hash)
            .fetch_one(db.pool())
            .await?;
        if remaining == 0 {
            // The store delete is idempotent, so a crash between the
            // row delete above and this delete leaves nothing behind
            // that the next run cannot finish.
            blobs.delete(&hash).await?;
            stats.blobs_deleted += 1;
        }
    }
    Ok(stats)
}

/// Bytes counted against quota (FR-V4): current versions of the user's
/// non-trashed files only.
pub async fn current_usage_bytes(db: &Db, owner_id: &str) -> AppResult<u64> {
    let total: Option<i64> = sqlx::query_scalar(
        "SELECT COALESCE(SUM(v.size_bytes), 0) FROM files f \
         JOIN versions v ON v.id = f.current_version_id \
         WHERE f.owner_id = ? AND f.is_deleted = 0",
    )
    .bind(owner_id)
    .fetch_optional(db.pool())
    .await?;
    Ok(u64::try_from(total.unwrap_or(0)).unwrap_or(0))
}

/// Effective storage cap for one user (FL-57): the per-user
/// `users.quota_bytes` override when set, otherwise the deployment
/// default passed in (`Config::default_quota_bytes`). NULL never means
/// unlimited — the default cap always applies. A stored negative value
/// (defensive: the column is nullable, not constrained) clamps to 0.
pub async fn effective_quota_bytes(
    db: &Db,
    owner_id: &str,
    default_quota_bytes: u64,
) -> AppResult<u64> {
    let stored: Option<Option<i64>> =
        sqlx::query_scalar("SELECT quota_bytes FROM users WHERE id = ?")
            .bind(owner_id)
            .fetch_optional(db.pool())
            .await?;
    Ok(match stored.flatten() {
        Some(value) => u64::try_from(value).unwrap_or(0),
        None => default_quota_bytes,
    })
}

/// Reject an upload that would take the effective owner past their cap
/// (FL-57): `used + additional > effective quota` is
/// `storage.quota_exceeded` (413). Callers enforce at creation with the
/// declared size and at finalisation with the actual size.
pub async fn check_quota(
    db: &Db,
    owner_id: &str,
    additional_bytes: u64,
    default_quota_bytes: u64,
) -> AppResult<()> {
    let quota = effective_quota_bytes(db, owner_id, default_quota_bytes).await?;
    let used = current_usage_bytes(db, owner_id).await?;
    if used.saturating_add(additional_bytes) > quota {
        return Err(AppError::QuotaExceeded);
    }
    Ok(())
}

/// Bytes held by non-current versions (FR-V4): shown separately so
/// versioning cannot become a quota loophole.
pub async fn version_storage_bytes(db: &Db, owner_id: &str) -> AppResult<u64> {
    let total: Option<i64> = sqlx::query_scalar(
        "SELECT COALESCE(SUM(v.size_bytes), 0) FROM files f \
         JOIN versions v ON v.file_id = f.id \
         WHERE f.owner_id = ? AND (f.current_version_id IS NULL OR v.id <> f.current_version_id)",
    )
    .bind(owner_id)
    .fetch_optional(db.pool())
    .await?;
    Ok(u64::try_from(total.unwrap_or(0)).unwrap_or(0))
}

/// Quota status for one user (FR-V4): effective quota (FL-57: the
/// stored override, or the deployment default — never unlimited),
/// current-version usage, version storage, and the total.
#[derive(Debug, Clone, Serialize)]
pub struct QuotaStatus {
    pub quota_bytes: u64,
    pub current_bytes: u64,
    pub version_bytes: u64,
    pub total_bytes: u64,
}

/// Compute a user's quota status.
pub async fn quota_status(
    db: &Db,
    owner_id: &str,
    default_quota_bytes: u64,
) -> AppResult<QuotaStatus> {
    let quota = effective_quota_bytes(db, owner_id, default_quota_bytes).await?;
    let current_bytes = current_usage_bytes(db, owner_id).await?;
    let version_bytes = version_storage_bytes(db, owner_id).await?;
    Ok(QuotaStatus {
        quota_bytes: quota,
        current_bytes,
        version_bytes,
        total_bytes: current_bytes.saturating_add(version_bytes),
    })
}

/// `prune_versions` job handler (FR-V3): the job worker (Stream 6)
/// registers this; payload is `{}` (all files) or `{"file_id": "..."}`.
/// The handler needs only the DB — pruning never touches blob bytes.
pub struct PruneVersionsHandler {
    db: Db,
}

impl PruneVersionsHandler {
    /// Build the handler for `db`.
    pub fn new(db: Db) -> Self {
        Self { db }
    }
}

#[async_trait]
impl JobHandler for PruneVersionsHandler {
    fn kind(&self) -> JobKind {
        JobKind::PruneVersions
    }

    async fn handle(&self, job: &Job) -> AppResult<()> {
        let file_id = job.payload.get("file_id").and_then(|value| value.as_str());
        let stats = prune_expired_versions(&self.db, file_id).await?;
        tracing::info!(
            files_scanned = stats.files_scanned,
            versions_pruned = stats.versions_pruned,
            "prune_versions job finished"
        );
        Ok(())
    }
}

/// `gc_blobs` job handler (FR-V2): the job worker (Stream 6) registers
/// this with the blob store the server was built with.
pub struct GcBlobsHandler<S: BlobStore> {
    db: Db,
    blobs: Arc<S>,
}

impl<S: BlobStore> GcBlobsHandler<S> {
    /// Build the handler for `db` and the blob store `blobs`.
    pub fn new(db: Db, blobs: Arc<S>) -> Self {
        Self { db, blobs }
    }
}

#[async_trait]
impl<S> JobHandler for GcBlobsHandler<S>
where
    S: BlobStore + 'static,
{
    fn kind(&self) -> JobKind {
        JobKind::GcBlobs
    }

    async fn handle(&self, _job: &Job) -> AppResult<()> {
        let stats = gc_blobs(&self.db, self.blobs.as_ref()).await?;
        tracing::info!(
            blobs_deleted = stats.blobs_deleted,
            blob_rows_deleted = stats.blob_rows_deleted,
            "gc_blobs job finished"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retention_keeps_the_newest_ten_and_never_the_current() {
        // 12 versions, current is v12: prune v1 and v2.
        let versions: Vec<(i64, bool)> = (1..=12).map(|v| (v, v == 12)).collect();
        assert_eq!(versions_to_prune(&versions, 10), vec![2, 1]);
    }

    #[test]
    fn retention_keeps_a_current_version_outside_the_newest_ten() {
        // Current is v3 (an old restore target); newest ten are v4..v13.
        // v3 must survive even though it falls outside the window.
        let mut versions: Vec<(i64, bool)> = (1..=13).map(|v| (v, v == 3)).collect();
        versions.sort_by_key(|a| std::cmp::Reverse(a.0));
        let pruned = versions_to_prune(&versions, 10);
        assert!(!pruned.contains(&3), "current version must never be pruned");
        assert_eq!(pruned.len(), 2);
        assert!(pruned.contains(&1) && pruned.contains(&2));
    }

    #[test]
    fn retention_prunes_nothing_when_under_the_limit() {
        let versions: Vec<(i64, bool)> = (1..=5).map(|v| (v, v == 5)).collect();
        assert!(versions_to_prune(&versions, 10).is_empty());
    }

    #[test]
    fn retention_with_a_zero_keep_prunes_everything_but_current() {
        let versions: Vec<(i64, bool)> = (1..=3).map(|v| (v, v == 2)).collect();
        let pruned = versions_to_prune(&versions, 0);
        assert_eq!(pruned.len(), 2);
        assert!(!pruned.contains(&2));
    }
}
