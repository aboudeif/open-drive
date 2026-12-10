//! Files and folders service (doc 03 §6 step 3.3; doc 02 FR-F1–F10,
//! FR-V1–V2, FR-E1–E2).
//!
//! Owns the folder tree, file CRUD, trash/restore/permanent delete,
//! cursor pagination, optimistic concurrency, streaming multipart
//! completion and the download target lookup. Blob bytes live behind the
//! foundation [`BlobStore`]; classification (detected MIME, category,
//! dimensions, audio tags) is Stream 4's media service — this module
//! only stores what it is given ([`Classification`]/[`apply_classification`])
//! and never derives a MIME type from an extension (FR-D2, FR-F9).
//!
//! Conventions:
//! - Every mutation records its audit event in the same transaction as
//!   the change (FR-L2, NFR-R1), via [`crate::audit::record`].
//! - Ownership is checked on every call: another owner's id behaves as
//!   "not found" (no existence oracle).
//! - Optimistic concurrency (FR-F5): files use the current version
//!   number as `base_version`; folders use their own `version` counter
//!   (migration 0013). The check is enforced by a conditional UPDATE, so
//!   two concurrent writers cannot both win.
//! - Trash (FR-F6): a file's trash creates a delete-marker version that
//!   becomes the current version (S3-style); the marker points at the
//!   same blob, so it costs one refcount, not one copy. Folder trash
//!   flags the folder and all descendants; activity events survive
//!   permanent deletion because `activity_events.file_id` has no FK.

use std::collections::HashMap;
use std::path::Path;

use serde::{Deserialize, Serialize, Serializer};
use serde_json::json;
use sqlx::SqlitePool;

use crate::audit::{ActivityEvent, Outcome};
use crate::config::{
    CHECKSUM_ALGORITHM, FILE_PATH_MAX_DEPTH, MAX_NAME_CHARS, MEDIA_SNIFF_BYTES, MILLIS_PER_SECOND,
    NODE_KIND_FILE, NODE_KIND_FOLDER, PAGE_OVERFETCH_ROWS, ROOT_FOLDER_NAME, SECS_PER_DAY,
    THUMBNAIL_GRID_PX, TRASH_RETENTION_DAYS,
};
use crate::db::{
    Db, SQLITE_BUSY_CODE, SQLITE_BUSY_SNAPSHOT_CODE, SQLITE_BUSY_TIMEOUT_CODE,
    SQLITE_UNIQUE_CONSTRAINT_CODE, now_epoch_ms,
};
use crate::error::{AppError, AppResult};
use crate::hash::BLAKE3_HEX_LEN;
use crate::jobs::{JobKind, JobQueue};
use crate::storage::{BlobStore, LocalBlobStore};
use crate::types::{Id, Page, SortOrder, SortedCursor};

use super::compression::find_report_for_version;
use super::media::ThumbnailStore;
use super::versions::current_usage_bytes;
use super::{Actor, RequestMeta, file_snapshot, folder_snapshot};

/// Milliseconds in the trash-retention window (FR-F6, [`TRASH_RETENTION_DAYS`]).
const TRASH_RETENTION_MS: i64 =
    TRASH_RETENTION_DAYS as i64 * SECS_PER_DAY as i64 * MILLIS_PER_SECOND;
/// Retries for a version insert that loses a race on the
/// `UNIQUE (file_id, version)` constraint (see
/// [`SQLITE_UNIQUE_CONSTRAINT_CODE`]).
/// A retry re-reads `MAX(version)` inside a fresh transaction.
/// This is a different retry budget from the background-job retry
/// budget `JOB_MAX_ATTEMPTS` in `config.rs`: the two share the value 3
/// by coincidence, not by design — do not merge them.
const VERSION_INSERT_MAX_ATTEMPTS: u32 = 3;

/// Whether a sqlx error is SQLite lock contention: `SQLITE_BUSY` (5),
/// `SQLITE_BUSY_TIMEOUT` (261) or `SQLITE_BUSY_SNAPSHOT` (517). In an
/// optimistic-concurrency path this means a concurrent writer won the
/// row, so the caller's `base_version` is stale and the right answer is
/// a 409, not a 500. The message text is never inspected.
fn is_lock_contention(err: &sqlx::Error) -> bool {
    match err {
        sqlx::Error::Database(db_err) => db_err.code().is_some_and(|code| {
            code == SQLITE_BUSY_CODE
                || code == SQLITE_BUSY_TIMEOUT_CODE
                || code == SQLITE_BUSY_SNAPSHOT_CODE
        }),
        _ => false,
    }
}

/// Validate a file or folder name (FR-F1): non-empty, at most
/// [`MAX_NAME_CHARS`] characters, no path separators, no NUL, and never
/// `.` or `..`.
pub fn validate_name(name: &str) -> AppResult<()> {
    if name.is_empty()
        || name.chars().count() > MAX_NAME_CHARS
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
        || name == "."
        || name == ".."
    {
        return Err(AppError::validation_failed("file.invalid_name"));
    }
    Ok(())
}

/// File category, as classified once at upload (FR-D2). The stored
/// string is the contract; `files` is the default view (D1: all files).
/// `Video` was added in v0.2.0 at Abdullah's request, overriding doc 02
/// FR-D7 (which excluded video from the 0.1.0 MVP); the stored value is
/// `"video"` (migration 0020 widens the `files.category` CHECK).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    Image,
    Audio,
    Video,
    #[default]
    Other,
}

impl Category {
    /// The stored string form.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Audio => "audio",
            Self::Video => "video",
            Self::Other => "other",
        }
    }

    /// Parse a stored or query string. Unknown values are a validation
    /// error (never silently treated as `other`).
    pub fn from_db_value(value: &str) -> AppResult<Self> {
        match value {
            "image" => Ok(Self::Image),
            "audio" => Ok(Self::Audio),
            "video" => Ok(Self::Video),
            "other" => Ok(Self::Other),
            _ => Err(AppError::validation_failed("file.invalid_category")),
        }
    }
}

/// The single canonical MIME type of a file: the detected MIME when
/// the media service classified the bytes, otherwise the extension
/// MIME. `detected_mime` / `extension_mime` stay on the DTO for
/// backward compatibility; new clients read `mime_type` only.
fn canonical_mime_type(detected: &Option<String>, extension: &Option<String>) -> Option<String> {
    detected.clone().or_else(|| extension.clone())
}

/// Action flags for one node. Derived from the node's kind and trash
/// state (the owner-or-admin policy: an owner may do everything the UI
/// offers for a live node; a trashed node may only be restored or
/// permanently deleted). The frontend renders actions from these flags,
/// never from static per-type logic. The `Default` value is the
/// deny-everything shape, used only when a DTO is deserialized from an
/// older payload that carried no flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Capabilities {
    pub can_download: bool,
    pub can_rename: bool,
    pub can_move: bool,
    pub can_delete: bool,
    pub can_share: bool,
    pub can_favorite: bool,
    pub can_restore: bool,
    pub can_comment: bool,
}

impl Capabilities {
    /// Flags for a file. A live file supports every action; a trashed
    /// file may only be restored or permanently deleted.
    pub fn for_file(is_deleted: bool) -> Self {
        if is_deleted {
            Self {
                can_delete: true,
                can_restore: true,
                ..Self::default()
            }
        } else {
            Self {
                can_download: true,
                can_rename: true,
                can_move: true,
                can_delete: true,
                can_share: true,
                can_favorite: true,
                can_restore: false,
                can_comment: true,
            }
        }
    }

    /// Flags for a folder. Folders cannot be favorited or commented on;
    /// the root folder cannot be renamed, moved or deleted, and can only
    /// be downloaded (as a ZIP) or shared. A trashed folder may only be
    /// restored or permanently deleted.
    pub fn for_folder(is_deleted: bool, is_root: bool) -> Self {
        if is_deleted {
            Self {
                can_delete: true,
                can_restore: true,
                ..Self::default()
            }
        } else if is_root {
            Self {
                can_download: true,
                can_share: true,
                ..Self::default()
            }
        } else {
            Self {
                can_download: true,
                can_rename: true,
                can_move: true,
                can_delete: true,
                can_share: true,
                ..Self::default()
            }
        }
    }
}

/// One file row, as returned by the API (current version number and size
/// joined from the `versions` table; `None` while a file has no version,
/// which only happens for a row created outside this service).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileDto {
    pub id: String,
    pub folder_id: String,
    pub owner_id: String,
    pub name: String,
    /// Node discriminator, always `"file"` on this DTO.
    #[serde(default)]
    pub kind: String,
    pub detected_mime: Option<String>,
    pub extension_mime: Option<String>,
    /// The single canonical MIME type (detected, else extension).
    #[serde(default)]
    pub mime_type: Option<String>,
    pub category: String,
    pub mime_mismatch: bool,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub duration_secs: Option<f64>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub title: Option<String>,
    pub track_no: Option<i64>,
    pub date_taken: Option<i64>,
    pub has_gps: bool,
    /// GPS latitude in decimal degrees (owner/admin DTOs only — never
    /// in share previews, decision D6).
    #[serde(default)]
    pub gps_latitude: Option<f64>,
    /// GPS longitude in decimal degrees (owner/admin DTOs only — never
    /// in share previews, decision D6).
    #[serde(default)]
    pub gps_longitude: Option<f64>,
    /// EXIF orientation (1–8).
    #[serde(default)]
    pub orientation: Option<i64>,
    /// EXIF camera (`Make Model`).
    #[serde(default)]
    pub camera: Option<String>,
    /// Video codec fourcc (e.g. `avc1`).
    #[serde(default)]
    pub codec: Option<String>,
    /// Whether embedded audio artwork was extracted (a thumbnail is
    /// served for such audio files, item 2.4).
    #[serde(default)]
    pub has_artwork: bool,
    pub current_version_id: Option<String>,
    /// Current version number — the content version (FR-V1).
    pub current_version: Option<i64>,
    /// Metadata version — the `base_version` for PATCH (FR-F5). Bumped
    /// on rename/move/trash/restore, never on content overwrite.
    pub version: i64,
    /// Size in bytes of the current version.
    pub size_bytes: Option<i64>,
    /// BLAKE3 hash of the current version's blob (the `checksum`
    /// verified at upload); `None` while a file has no version.
    #[serde(default)]
    pub checksum: Option<String>,
    /// The hash algorithm of `checksum`, when a checksum is present.
    #[serde(default)]
    pub checksum_algorithm: Option<String>,
    /// Relative thumbnail reference (`files/{id}/thumbnail?size=…`),
    /// present only for images; the caller prepends the API base.
    #[serde(default)]
    pub thumbnail_url: Option<String>,
    /// Whether the caller has favorited this file (enriched by the
    /// listing endpoints; `false` for a plain single-row fetch).
    #[serde(default)]
    pub is_favorite: bool,
    /// The actions the caller may take on this file.
    #[serde(default)]
    pub capabilities: Capabilities,
    pub is_deleted: bool,
    pub deleted_at: Option<i64>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// One folder row, as returned by the API. `version` is the
/// optimistic-concurrency counter for folder rename/move (FR-F5).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FolderDto {
    pub id: String,
    pub parent_id: Option<String>,
    pub owner_id: String,
    pub name: String,
    /// Node discriminator, always `"folder"` on this DTO.
    #[serde(default)]
    pub kind: String,
    pub version: i64,
    /// Number of live direct children (files + subfolders) — `0` for a
    /// folder returned by a single-row fetch, where the count is not
    /// computed.
    #[serde(default)]
    pub child_count: i64,
    /// Aggregate size in bytes of the live files in the subtree (the
    /// current version of each file) — `0` for a single-row fetch.
    #[serde(default)]
    pub size_bytes: i64,
    /// The actions the caller may take on this folder.
    #[serde(default)]
    pub capabilities: Capabilities,
    pub is_deleted: bool,
    pub deleted_at: Option<i64>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// One item of a unified listing: a file or a folder (FR-F8).
///
/// Serialized FLAT: the inner DTO's fields plus `"kind": "file" |
/// "folder"` — the frontend parses a flat DTO with a `kind`
/// discriminator, not serde's externally-tagged `{"File": {...}}`
/// shape. Null-valued keys are stripped: the frontend's DTOs use
/// `#[serde(default)]`, so a missing field defaults, but an explicit
/// `null` into a non-`Option` field would fail to parse.
#[derive(Debug, Clone)]
pub enum ListItem {
    File(Box<FileDto>),
    Folder(FolderDto),
}

impl Serialize for ListItem {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let (mut value, kind) = match self {
            Self::File(file) => (
                serde_json::to_value(file).map_err(serde::ser::Error::custom)?,
                "file",
            ),
            Self::Folder(folder) => (
                serde_json::to_value(folder).map_err(serde::ser::Error::custom)?,
                "folder",
            ),
        };
        let object = value.as_object_mut().ok_or_else(|| {
            serde::ser::Error::custom("ListItem DTO must serialize to a JSON object")
        })?;
        object.retain(|_, value| !value.is_null());
        object.insert(
            "kind".to_string(),
            serde_json::Value::String(kind.to_string()),
        );
        value.serialize(serializer)
    }
}

impl ListItem {
    fn id(&self) -> &str {
        match self {
            Self::File(file) => &file.id,
            Self::Folder(folder) => &folder.id,
        }
    }
}

#[derive(Debug, sqlx::FromRow)]
pub(crate) struct FileRow {
    id: String,
    folder_id: String,
    owner_id: String,
    name: String,
    detected_mime: Option<String>,
    extension_mime: Option<String>,
    category: String,
    mime_mismatch: i64,
    width: Option<i64>,
    height: Option<i64>,
    duration_secs: Option<f64>,
    artist: Option<String>,
    album: Option<String>,
    title: Option<String>,
    track_no: Option<i64>,
    date_taken: Option<i64>,
    has_gps: i64,
    gps_latitude: Option<f64>,
    gps_longitude: Option<f64>,
    orientation: Option<i64>,
    camera: Option<String>,
    codec: Option<String>,
    has_artwork: i64,
    current_version_id: Option<String>,
    current_version: Option<i64>,
    version: i64,
    size_bytes: Option<i64>,
    /// BLAKE3 hash of the current version's blob.
    checksum: Option<String>,
    is_deleted: i64,
    deleted_at: Option<i64>,
    created_at: i64,
    updated_at: i64,
}

impl From<FileRow> for FileDto {
    fn from(row: FileRow) -> Self {
        let is_deleted = row.is_deleted != 0;
        let mime_type = canonical_mime_type(&row.detected_mime, &row.extension_mime);
        let checksum_algorithm = row
            .checksum
            .as_ref()
            .map(|_| CHECKSUM_ALGORITHM.to_string());
        // A thumbnail exists for images, and for audio/video with
        // embedded artwork (items 2.4, 2.3); anything else serves no
        // thumbnail.
        let thumbnail_url = if row.category == Category::Image.as_str()
            || ((row.category == Category::Audio.as_str()
                || row.category == Category::Video.as_str())
                && row.has_artwork != 0)
        {
            Some(format!(
                "files/{}/thumbnail?size={}",
                row.id, THUMBNAIL_GRID_PX
            ))
        } else {
            None
        };
        Self {
            id: row.id,
            folder_id: row.folder_id,
            owner_id: row.owner_id,
            name: row.name,
            kind: NODE_KIND_FILE.to_string(),
            detected_mime: row.detected_mime,
            extension_mime: row.extension_mime,
            mime_type,
            category: row.category,
            mime_mismatch: row.mime_mismatch != 0,
            width: row.width,
            height: row.height,
            duration_secs: row.duration_secs,
            artist: row.artist,
            album: row.album,
            title: row.title,
            track_no: row.track_no,
            date_taken: row.date_taken,
            has_gps: row.has_gps != 0,
            gps_latitude: row.gps_latitude,
            gps_longitude: row.gps_longitude,
            orientation: row.orientation,
            camera: row.camera,
            codec: row.codec,
            has_artwork: row.has_artwork != 0,
            current_version_id: row.current_version_id,
            current_version: row.current_version,
            version: row.version,
            size_bytes: row.size_bytes,
            checksum: row.checksum,
            checksum_algorithm,
            thumbnail_url,
            is_favorite: false,
            capabilities: Capabilities::for_file(is_deleted),
            is_deleted,
            deleted_at: row.deleted_at,
            created_at: row.created_at,
            updated_at: row.updated_at,
        }
    }
}

#[derive(Debug, sqlx::FromRow)]
struct FolderRow {
    id: String,
    parent_id: Option<String>,
    owner_id: String,
    name: String,
    version: i64,
    is_deleted: i64,
    deleted_at: Option<i64>,
    created_at: i64,
    updated_at: i64,
}

impl From<FolderRow> for FolderDto {
    fn from(row: FolderRow) -> Self {
        let is_deleted = row.is_deleted != 0;
        let is_root = row.parent_id.is_none();
        Self {
            id: row.id,
            parent_id: row.parent_id,
            owner_id: row.owner_id,
            name: row.name,
            kind: NODE_KIND_FOLDER.to_string(),
            version: row.version,
            child_count: 0,
            size_bytes: 0,
            capabilities: Capabilities::for_folder(is_deleted, is_root),
            is_deleted,
            deleted_at: row.deleted_at,
            created_at: row.created_at,
            updated_at: row.updated_at,
        }
    }
}

/// Columns of `files` joined to the current version, for `SELECT`s that
/// return a [`FileDto`]. Kept as one fragment so every query returns the
/// same shape.
pub(crate) const FILE_COLUMNS: &str = "f.id, f.folder_id, f.owner_id, f.name, \
    f.detected_mime, f.extension_mime, f.category, f.mime_mismatch, \
    f.width, f.height, f.duration_secs, f.artist, f.album, f.title, \
    f.track_no, f.date_taken, f.has_gps, f.gps_latitude, f.gps_longitude, \
    f.orientation, f.camera, f.codec, f.has_artwork, f.current_version_id, \
    v.version AS current_version, f.metadata_version AS version, v.size_bytes AS size_bytes, \
    v.blob_hash AS checksum, \
    f.is_deleted, f.deleted_at, f.created_at, f.updated_at";
/// Join fragment for the current version of a file row.
const FILE_VERSION_JOIN: &str = "FROM files f LEFT JOIN versions v ON v.id = f.current_version_id";

/// Fetch one file (owned by `actor`, not deleted) with its current
/// version. `NotFound` when it does not exist or belongs to someone else.
pub async fn get_file(db: &Db, actor: &Actor, file_id: &str) -> AppResult<FileDto> {
    // Built with `QueryBuilder` (not `format!`): the column/join
    // fragments are static and the values are bound parameters, so no
    // string-concatenated SQL ever reaches the driver.
    let mut builder = sqlx::QueryBuilder::new("SELECT ");
    builder.push(FILE_COLUMNS);
    builder.push(" ");
    builder.push(FILE_VERSION_JOIN);
    builder.push(" WHERE f.id = ");
    builder.push_bind(file_id);
    builder.push(" AND f.owner_id = ");
    builder.push_bind(&actor.user_id);
    builder.push(" AND f.is_deleted = 0");
    let row: Option<FileRow> = builder.build_query_as().fetch_optional(db.pool()).await?;
    row.map(FileDto::from).ok_or(AppError::NotFound)
}

/// Fetch one file regardless of trash state (for delete/restore flows
/// in the routes, which must distinguish "trashed" from "missing").
/// `NotFound` when it does not exist or belongs to someone else.
pub async fn get_file_including_deleted(
    db: &Db,
    actor: &Actor,
    file_id: &str,
) -> AppResult<FileDto> {
    get_file_any_state(db.pool(), &actor.user_id, file_id)
        .await?
        .ok_or(AppError::NotFound)
}

/// Fetch one file even when trashed (for trash/restore/version flows).
/// `pub(crate)`: sibling services need it; routes use [`get_file`] or
/// [`get_file_including_deleted`].
pub(crate) async fn get_file_any_state(
    pool: &SqlitePool,
    owner_id: &str,
    file_id: &str,
) -> AppResult<Option<FileDto>> {
    let mut builder = sqlx::QueryBuilder::new("SELECT ");
    builder.push(FILE_COLUMNS);
    builder.push(" ");
    builder.push(FILE_VERSION_JOIN);
    builder.push(" WHERE f.id = ");
    builder.push_bind(file_id);
    builder.push(" AND f.owner_id = ");
    builder.push_bind(owner_id);
    let row: Option<FileRow> = builder.build_query_as().fetch_optional(pool).await?;
    Ok(row.map(FileDto::from))
}

/// Fetch one folder (owned by `actor`). `NotFound` otherwise.
pub async fn get_folder(db: &Db, actor: &Actor, folder_id: &str) -> AppResult<FolderDto> {
    let row: Option<FolderRow> =
        sqlx::query_as("SELECT * FROM folders WHERE id = ? AND owner_id = ?")
            .bind(folder_id)
            .bind(&actor.user_id)
            .fetch_optional(db.pool())
            .await?;
    row.map(FolderDto::from).ok_or(AppError::NotFound)
}

/// Fetch a file or a folder by id, for `GET /api/v1/nodes/{id}`. Files are
/// tried first; a trashed item is `NotFound`.
pub async fn get_item(db: &Db, actor: &Actor, id: &str) -> AppResult<ListItem> {
    if let Ok(file) = get_file(db, actor, id).await {
        return Ok(ListItem::File(Box::new(file)));
    }
    let folder = get_folder(db, actor, id).await?;
    if folder.is_deleted {
        return Err(AppError::NotFound);
    }
    Ok(ListItem::Folder(folder))
}

/// The caller's root folder (the single `parent_id IS NULL` folder), or
/// `None` when it does not exist yet.
async fn find_root_folder(pool: &SqlitePool, owner_id: &str) -> AppResult<Option<FolderDto>> {
    let row: Option<FolderRow> = sqlx::query_as(
        "SELECT * FROM folders WHERE owner_id = ? AND parent_id IS NULL \
         ORDER BY created_at ASC LIMIT 1",
    )
    .bind(owner_id)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(FolderDto::from))
}

/// Ensure the caller's root folder exists, creating it on first use.
/// The root folder is an internal container (the frontend hides it); its
/// creation is not a user action, so no audit event is recorded.
pub async fn ensure_root_folder(db: &Db, owner_id: &str) -> AppResult<FolderDto> {
    if let Some(root) = find_root_folder(db.pool(), owner_id).await? {
        return Ok(root);
    }
    let now_ms = now_epoch_ms();
    let id = Id::new().to_string();
    sqlx::query(
        "INSERT INTO folders (id, parent_id, owner_id, name, version, is_deleted, created_at, updated_at) \
         VALUES (?, NULL, ?, ?, 1, 0, ?, ?)",
    )
    .bind(&id)
    .bind(owner_id)
    .bind(ROOT_FOLDER_NAME)
    .bind(now_ms)
    .bind(now_ms)
    .execute(db.pool())
    .await?;
    Ok(FolderDto {
        id,
        parent_id: None,
        owner_id: owner_id.to_string(),
        name: ROOT_FOLDER_NAME.to_string(),
        kind: NODE_KIND_FOLDER.to_string(),
        version: 1,
        child_count: 0,
        size_bytes: 0,
        capabilities: Capabilities::for_folder(false, true),
        is_deleted: false,
        deleted_at: None,
        created_at: now_ms,
        updated_at: now_ms,
    })
}

/// Create a folder (FR-F1). `parent_id` `None` means "under the root
/// folder". A duplicate folder name under the same parent is a 409.
pub async fn create_folder(
    db: &Db,
    actor: &Actor,
    meta: &RequestMeta,
    parent_id: Option<&str>,
    name: &str,
) -> AppResult<FolderDto> {
    validate_name(name)?;
    let parent = match parent_id {
        Some(id) => {
            let folder = get_folder(db, actor, id).await?;
            if folder.is_deleted {
                return Err(AppError::NotFound);
            }
            folder
        }
        None => ensure_root_folder(db, &actor.user_id).await?,
    };
    let clash: Option<String> = sqlx::query_scalar(
        "SELECT id FROM folders WHERE parent_id = ? AND owner_id = ? AND name = ? AND is_deleted = 0",
    )
    .bind(&parent.id)
    .bind(&actor.user_id)
    .bind(name)
    .fetch_optional(db.pool())
    .await?;
    if clash.is_some() {
        return Err(AppError::Conflict);
    }
    let now_ms = now_epoch_ms();
    let id = Id::new().to_string();
    // Snapshot the parent BEFORE opening the transaction: the snapshot
    // reads through the pool (a second connection) while the
    // transaction below writes `folders`, and on the shared-cache
    // `:memory:` SQLite the core tests use, a second connection can
    // never read a table an open transaction has written — the read
    // waits until the transaction commits, which waits for the read.
    // The parent row is already committed, so the snapshot is the same
    // either way; the new folder's path is the parent path plus its
    // own name.
    let (_, parent_path) = folder_snapshot(db, &parent.id).await?;
    let mut tx = db.pool().begin().await?;
    sqlx::query(
        "INSERT INTO folders (id, parent_id, owner_id, name, version, is_deleted, created_at, updated_at) \
         VALUES (?, ?, ?, ?, 1, 0, ?, ?)",
    )
    .bind(&id)
    .bind(&parent.id)
    .bind(&actor.user_id)
    .bind(name)
    .bind(now_ms)
    .bind(now_ms)
    .execute(&mut *tx)
    .await?;
    let path = match parent_path {
        Some(prefix) => format!("{prefix}/{name}"),
        None => name.to_string(),
    };
    let mut event = ActivityEvent::file_action(&actor.user_id, "folder.created", &id, name);
    event.target_type = Some("folder".to_string());
    event.target_id = Some(id.clone());
    event.file_id = None;
    event.file_path_snapshot = Some(path);
    apply_meta(&mut event, meta);
    crate::audit::record(&mut tx, &event).await?;
    tx.commit().await?;
    Ok(FolderDto {
        id,
        parent_id: Some(parent.id),
        owner_id: actor.user_id.clone(),
        name: name.to_string(),
        kind: NODE_KIND_FOLDER.to_string(),
        version: 1,
        child_count: 0,
        size_bytes: 0,
        capabilities: Capabilities::for_folder(false, false),
        is_deleted: false,
        deleted_at: None,
        created_at: now_ms,
        updated_at: now_ms,
    })
}

/// Sort key for the files listing (`sort` query parameter, Phase 1
/// item 1.5). The default is `created_at`, matching the listing's
/// historical order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeSortKey {
    CreatedAt,
    UpdatedAt,
    Name,
    Size,
}

impl NodeSortKey {
    /// Parse the `sort` query parameter.
    pub fn parse(value: &str) -> AppResult<Self> {
        match value {
            "created_at" => Ok(Self::CreatedAt),
            "updated_at" => Ok(Self::UpdatedAt),
            "name" => Ok(Self::Name),
            "size" => Ok(Self::Size),
            _ => Err(AppError::validation_failed("list.invalid_sort")),
        }
    }
}

/// One sort-key value in a merged listing (folders + files). Numeric
/// keys sort as numbers, name keys as strings; the two are never
/// mixed inside one listing because the sort key is fixed per request.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum SortKeyValue {
    Num(i64),
    Text(String),
}

/// Push one sort-key value as a bind parameter.
pub(crate) fn push_sort_key(builder: &mut sqlx::QueryBuilder<sqlx::Sqlite>, key: &SortKeyValue) {
    match key {
        SortKeyValue::Num(value) => {
            builder.push_bind(value);
        }
        SortKeyValue::Text(value) => {
            builder.push_bind(value);
        }
    }
}

/// Push a keyset predicate for a sorted listing: `(key <op> ? OR
/// (key = ? AND id <op> ?))`, where `<op>` follows the sort order.
/// The column and id column are static fragments chosen by the
/// caller; the key and id are bound parameters.
pub(crate) fn push_keyset_predicate(
    builder: &mut sqlx::QueryBuilder<sqlx::Sqlite>,
    column: &str,
    id_column: &str,
    order: SortOrder,
    key: &SortKeyValue,
    cursor_id: &str,
) {
    let op = order.keyset_op();
    builder.push(" AND (");
    builder.push(column);
    builder.push(" ");
    builder.push(op);
    builder.push(" ");
    push_sort_key(builder, key);
    builder.push(" OR (");
    builder.push(column);
    builder.push(" = ");
    push_sort_key(builder, key);
    builder.push(" AND ");
    builder.push(id_column);
    builder.push(" ");
    builder.push(op);
    builder.push(" ");
    builder.push_bind(cursor_id);
    builder.push("))");
}

/// The sort-key value of a decoded cursor for the given sort key.
/// A token minted for a different sort key (numeric vs string) is an
/// invalid token.
pub(crate) fn cursor_sort_key(sort: NodeSortKey, cursor: &SortedCursor) -> AppResult<SortKeyValue> {
    match sort {
        NodeSortKey::Name => Ok(SortKeyValue::Text(cursor.key_str()?.to_string())),
        _ => Ok(SortKeyValue::Num(cursor.key_i64()?)),
    }
}

/// Aggregate child count + subtree size for a set of folders, in two
/// bulk queries (one per aggregate). `child_count` is the number of
/// direct children (files + subfolders) in the same deleted-state view
/// as the listing (`trash`); `size_bytes` is the total current-version
/// size of the files in the whole subtree. Folders absent from the
/// result have no children and an empty subtree.
pub async fn folder_aggregates(
    db: &Db,
    owner_id: &str,
    folder_ids: &[String],
    trash: bool,
) -> AppResult<HashMap<String, (i64, i64)>> {
    let mut out: HashMap<String, (i64, i64)> = HashMap::new();
    if folder_ids.is_empty() {
        return Ok(out);
    }
    let folder_deleted = if trash {
        "is_deleted != 0"
    } else {
        "is_deleted = 0"
    };
    let file_deleted = if trash {
        "is_deleted != 0"
    } else {
        "is_deleted = 0"
    };
    // Direct-child counts (files + subfolders) in one query.
    let mut count_builder = sqlx::QueryBuilder::new(
        "SELECT folder_id, COUNT(*) AS n FROM ( \
         SELECT parent_id AS folder_id FROM folders WHERE owner_id = ",
    );
    count_builder.push_bind(owner_id);
    count_builder.push(" AND parent_id IN (");
    {
        let mut separated = count_builder.separated(", ");
        for id in folder_ids {
            separated.push_bind(id);
        }
    }
    count_builder.push(") AND ");
    count_builder.push(folder_deleted);
    count_builder.push(" UNION ALL SELECT folder_id FROM files WHERE owner_id = ");
    count_builder.push_bind(owner_id);
    count_builder.push(" AND folder_id IN (");
    {
        let mut separated = count_builder.separated(", ");
        for id in folder_ids {
            separated.push_bind(id);
        }
    }
    count_builder.push(") AND ");
    count_builder.push(file_deleted);
    count_builder.push(") GROUP BY folder_id");
    let counts: Vec<(String, i64)> = count_builder.build_query_as().fetch_all(db.pool()).await?;
    for (id, count) in counts {
        out.entry(id).or_default().0 = count;
    }
    // Subtree sizes via a recursive CTE over the folder tree.
    let mut size_builder = sqlx::QueryBuilder::new(
        "WITH RECURSIVE subtree(root_id, folder_id) AS ( \
         SELECT id, id FROM folders WHERE owner_id = ",
    );
    size_builder.push_bind(owner_id);
    size_builder.push(" AND id IN (");
    {
        let mut separated = size_builder.separated(", ");
        for id in folder_ids {
            separated.push_bind(id);
        }
    }
    size_builder.push(
        ") UNION ALL SELECT s.root_id, f.id FROM folders f \
         JOIN subtree s ON f.parent_id = s.folder_id WHERE f.owner_id = ",
    );
    size_builder.push_bind(owner_id);
    size_builder.push(" AND f.");
    size_builder.push(folder_deleted);
    size_builder.push(
        ") SELECT s.root_id, COALESCE(SUM(COALESCE(v.size_bytes, 0)), 0) AS total \
         FROM subtree s LEFT JOIN files fl ON fl.folder_id = s.folder_id AND fl.owner_id = ",
    );
    size_builder.push_bind(owner_id);
    size_builder.push(" AND fl.");
    size_builder.push(file_deleted);
    size_builder.push(" LEFT JOIN versions v ON v.id = fl.current_version_id GROUP BY s.root_id");
    let sizes: Vec<(String, i64)> = size_builder.build_query_as().fetch_all(db.pool()).await?;
    for (id, total) in sizes {
        out.entry(id).or_default().1 = total;
    }
    Ok(out)
}

/// The ids of the caller's favorites among `file_ids`, in one query.
async fn favorite_ids(
    db: &Db,
    user_id: &str,
    file_ids: &[String],
) -> AppResult<std::collections::HashSet<String>> {
    if file_ids.is_empty() {
        return Ok(std::collections::HashSet::new());
    }
    let mut builder = sqlx::QueryBuilder::new("SELECT file_id FROM favorites WHERE user_id = ");
    builder.push_bind(user_id);
    builder.push(" AND file_id IN (");
    {
        let mut separated = builder.separated(", ");
        for id in file_ids {
            separated.push_bind(id);
        }
    }
    builder.push(")");
    let ids: Vec<String> = builder.build_query_scalar().fetch_all(db.pool()).await?;
    Ok(ids.into_iter().collect())
}

/// Fill `is_favorite` on a batch of file DTOs with one query. Files
/// with no favorite row stay `false`.
pub async fn enrich_file_favorites(db: &Db, user_id: &str, files: &mut [FileDto]) -> AppResult<()> {
    if files.is_empty() {
        return Ok(());
    }
    let ids: Vec<String> = files.iter().map(|file| file.id.clone()).collect();
    let fav = favorite_ids(db, user_id, &ids).await?;
    for file in files.iter_mut() {
        file.is_favorite = fav.contains(&file.id);
    }
    Ok(())
}

/// Fill `child_count` / `size_bytes` on a batch of folder DTOs with the
/// bulk aggregates from [`folder_aggregates`].
pub async fn enrich_folder_aggregates(
    db: &Db,
    owner_id: &str,
    folders: &mut [FolderDto],
    trash: bool,
) -> AppResult<()> {
    if folders.is_empty() {
        return Ok(());
    }
    let ids: Vec<String> = folders.iter().map(|folder| folder.id.clone()).collect();
    let aggregates = folder_aggregates(db, owner_id, &ids, trash).await?;
    for folder in folders.iter_mut() {
        if let Some((count, size)) = aggregates.get(&folder.id) {
            folder.child_count = *count;
            folder.size_bytes = *size;
        }
    }
    Ok(())
}

/// Enrich one unified listing page: `is_favorite` on its files,
/// `child_count` / `size_bytes` on its folders.
pub async fn enrich_list_items(
    db: &Db,
    actor: &Actor,
    items: &mut [ListItem],
    trash: bool,
) -> AppResult<()> {
    let file_ids: Vec<String> = items
        .iter()
        .filter_map(|item| match item {
            ListItem::File(file) => Some(file.id.clone()),
            ListItem::Folder(_) => None,
        })
        .collect();
    let folder_ids: Vec<String> = items
        .iter()
        .filter_map(|item| match item {
            ListItem::Folder(folder) => Some(folder.id.clone()),
            ListItem::File(_) => None,
        })
        .collect();
    let fav = favorite_ids(db, &actor.user_id, &file_ids).await?;
    let aggregates = folder_aggregates(db, &actor.user_id, &folder_ids, trash).await?;
    for item in items.iter_mut() {
        match item {
            ListItem::File(file) => file.is_favorite = fav.contains(&file.id),
            ListItem::Folder(folder) => {
                if let Some((count, size)) = aggregates.get(&folder.id) {
                    folder.child_count = *count;
                    folder.size_bytes = *size;
                }
            }
        }
    }
    Ok(())
}

/// One folder row plus its subtree size, for the `size` sort of
/// [`list_children`]. The columns are listed explicitly (not `f.*`)
/// so the aggregate has a stable name to decode.
#[derive(Debug, sqlx::FromRow)]
struct FolderSizeRow {
    id: String,
    parent_id: Option<String>,
    owner_id: String,
    name: String,
    version: i64,
    is_deleted: i64,
    deleted_at: Option<i64>,
    created_at: i64,
    updated_at: i64,
    agg_size: i64,
}

impl FolderSizeRow {
    /// The folder DTO (with `size_bytes` pre-filled from the sort
    /// aggregate) plus the sort key itself.
    fn into_folder_dto(self) -> (FolderDto, i64) {
        let is_deleted = self.is_deleted != 0;
        let is_root = self.parent_id.is_none();
        let agg_size = self.agg_size;
        (
            FolderDto {
                id: self.id,
                parent_id: self.parent_id,
                owner_id: self.owner_id,
                name: self.name,
                kind: NODE_KIND_FOLDER.to_string(),
                version: self.version,
                child_count: 0,
                size_bytes: agg_size,
                capabilities: Capabilities::for_folder(is_deleted, is_root),
                is_deleted,
                deleted_at: self.deleted_at,
                created_at: self.created_at,
                updated_at: self.updated_at,
            },
            agg_size,
        )
    }
}

/// Parameters for [`list_children`], grouped into one struct so the
/// function stays within the argument-count lint.
pub struct ListChildrenParams<'a> {
    pub parent_id: Option<&'a str>,
    pub category: Option<&'a str>,
    pub trash: bool,
    pub page_size: u32,
    pub sort: NodeSortKey,
    pub order: SortOrder,
    pub cursor: Option<SortedCursor>,
}

/// Shared inputs for the two per-table fetches of [`list_children`],
/// grouped into one struct for the same reason.
struct ChildrenFetch<'a> {
    parent_id: &'a str,
    trash: bool,
    sort: NodeSortKey,
    order: SortOrder,
    cursor: Option<&'a SortedCursor>,
    fetch: i64,
}

/// Fetch one page of subfolders for [`list_children`], ordered by a
/// non-size sort key. Returns the DTOs; the sort key of each row is
/// recovered from the DTO itself by the caller.
async fn fetch_folders(
    db: &Db,
    actor: &Actor,
    fetch: &ChildrenFetch<'_>,
) -> AppResult<Vec<FolderDto>> {
    let sort = fetch.sort;
    let order = fetch.order;
    let column = match sort {
        NodeSortKey::CreatedAt => "created_at",
        NodeSortKey::UpdatedAt => "updated_at",
        NodeSortKey::Name => "name",
        // Unreachable: `list_children` routes size sorts to
        // `fetch_folders_by_size` (the aggregate has no plain column).
        // Kept so the match stays exhaustive.
        NodeSortKey::Size => "agg_size",
    };
    let folder_deleted = if fetch.trash {
        "is_deleted != 0"
    } else {
        "is_deleted = 0"
    };
    let mut builder = sqlx::QueryBuilder::new("SELECT * FROM folders WHERE owner_id = ");
    builder.push_bind(&actor.user_id);
    builder.push(" AND parent_id = ");
    builder.push_bind(fetch.parent_id);
    builder.push(" AND ");
    builder.push(folder_deleted);
    if let Some(cursor) = fetch.cursor {
        let key = cursor_sort_key(sort, cursor)?;
        push_keyset_predicate(&mut builder, column, "id", order, &key, &cursor.id);
    }
    builder.push(" ORDER BY ");
    builder.push(column);
    builder.push(" ");
    builder.push(order.sql());
    builder.push(", id ");
    builder.push(order.sql());
    builder.push(" LIMIT ");
    builder.push_bind(fetch.fetch);
    let rows: Vec<FolderRow> = builder.build_query_as().fetch_all(db.pool()).await?;
    Ok(rows.into_iter().map(FolderDto::from).collect())
}

/// Fetch one page of subfolders for [`list_children`], ordered by
/// subtree size. The keyset predicate is a `HAVING` clause: the size
/// is an aggregate, so it does not exist until after the `GROUP BY`.
/// Returns each DTO with its sort key (the subtree size).
async fn fetch_folders_by_size(
    db: &Db,
    actor: &Actor,
    fetch: &ChildrenFetch<'_>,
) -> AppResult<Vec<(FolderDto, i64)>> {
    let order = fetch.order;
    let folder_deleted = if fetch.trash {
        "is_deleted != 0"
    } else {
        "is_deleted = 0"
    };
    let file_deleted = if fetch.trash {
        "fl.is_deleted != 0"
    } else {
        "fl.is_deleted = 0"
    };
    let mut builder = sqlx::QueryBuilder::new(
        "WITH RECURSIVE subtree(root_id, folder_id) AS ( \
         SELECT id, id FROM folders WHERE owner_id = ",
    );
    builder.push_bind(&actor.user_id);
    builder.push(" AND parent_id = ");
    builder.push_bind(fetch.parent_id);
    builder.push(" AND ");
    builder.push(folder_deleted);
    builder.push(
        " UNION ALL SELECT s.root_id, f.id FROM folders f \
         JOIN subtree s ON f.parent_id = s.folder_id WHERE f.owner_id = ",
    );
    builder.push_bind(&actor.user_id);
    builder.push(" AND f.");
    builder.push(folder_deleted);
    builder.push(
        ") SELECT f.id, f.parent_id, f.owner_id, f.name, f.version, f.is_deleted, \
         f.deleted_at, f.created_at, f.updated_at, \
         COALESCE(SUM(COALESCE(v.size_bytes, 0)), 0) AS agg_size \
         FROM folders f JOIN subtree s ON s.root_id = f.id \
         LEFT JOIN files fl ON fl.folder_id = s.folder_id AND fl.owner_id = ",
    );
    builder.push_bind(&actor.user_id);
    builder.push(" AND ");
    builder.push(file_deleted);
    builder.push(
        " LEFT JOIN versions v ON v.id = fl.current_version_id \
         WHERE f.owner_id = ",
    );
    builder.push_bind(&actor.user_id);
    builder.push(" AND f.parent_id = ");
    builder.push_bind(fetch.parent_id);
    builder.push(" AND f.");
    builder.push(folder_deleted);
    builder.push(
        " GROUP BY f.id, f.parent_id, f.owner_id, f.name, f.version, f.is_deleted, \
         f.deleted_at, f.created_at, f.updated_at",
    );
    if let Some(cursor) = fetch.cursor {
        let key = cursor.key_i64()?;
        builder.push(" HAVING (agg_size ");
        builder.push(order.keyset_op());
        builder.push(" ");
        builder.push_bind(key);
        builder.push(" OR (agg_size = ");
        builder.push_bind(key);
        builder.push(" AND f.id ");
        builder.push(order.keyset_op());
        builder.push(" ");
        builder.push_bind(&cursor.id);
        builder.push("))");
    }
    builder.push(" ORDER BY agg_size ");
    builder.push(order.sql());
    builder.push(", f.id ");
    builder.push(order.sql());
    builder.push(" LIMIT ");
    builder.push_bind(fetch.fetch);
    let rows: Vec<FolderSizeRow> = builder.build_query_as().fetch_all(db.pool()).await?;
    Ok(rows
        .into_iter()
        .map(FolderSizeRow::into_folder_dto)
        .collect())
}

struct FileScopeFetch<'a> {
    parent_id: Option<&'a str>,
    trash: bool,
    sort: NodeSortKey,
    order: SortOrder,
    cursor: Option<&'a SortedCursor>,
    fetch: i64,
    category: Option<Category>,
}

/// Fetch one page of files for [`list_children`] or [`list_all_files`],
/// ordered by the sort key. A file with no current version sorts as size `0`.
async fn fetch_files_in_scope(
    db: &Db,
    actor: &Actor,
    query: &FileScopeFetch<'_>,
) -> AppResult<Vec<FileDto>> {
    let sort = query.sort;
    let order = query.order;
    let column = match sort {
        NodeSortKey::CreatedAt => "f.created_at",
        NodeSortKey::UpdatedAt => "f.updated_at",
        NodeSortKey::Name => "f.name",
        NodeSortKey::Size => "COALESCE(v.size_bytes, 0)",
    };
    let file_deleted = if query.trash {
        "f.is_deleted != 0"
    } else {
        "f.is_deleted = 0"
    };
    let mut builder = sqlx::QueryBuilder::new("SELECT ");
    builder.push(FILE_COLUMNS);
    builder.push(" ");
    builder.push(FILE_VERSION_JOIN);
    builder.push(" WHERE f.owner_id = ");
    builder.push_bind(&actor.user_id);
    if let Some(parent_id) = query.parent_id {
        builder.push(" AND f.folder_id = ");
        builder.push_bind(parent_id);
    }
    builder.push(" AND ");
    builder.push(file_deleted);
    if let Some(category) = query.category {
        builder.push(" AND f.category = ");
        builder.push_bind(category.as_str());
    }
    if let Some(cursor) = query.cursor {
        let key = cursor_sort_key(sort, cursor)?;
        push_keyset_predicate(&mut builder, column, "f.id", order, &key, &cursor.id);
    }
    builder.push(" ORDER BY ");
    builder.push(column);
    builder.push(" ");
    builder.push(order.sql());
    builder.push(", f.id ");
    builder.push(order.sql());
    builder.push(" LIMIT ");
    builder.push_bind(query.fetch);
    let rows: Vec<FileRow> = builder.build_query_as().fetch_all(db.pool()).await?;
    Ok(rows.into_iter().map(FileDto::from).collect())
}

/// Fetch one page of files inside a single parent folder for [`list_children`].
async fn fetch_files(
    db: &Db,
    actor: &Actor,
    fetch: &ChildrenFetch<'_>,
    category: Option<Category>,
) -> AppResult<Vec<FileDto>> {
    fetch_files_in_scope(
        db,
        actor,
        &FileScopeFetch {
            parent_id: Some(fetch.parent_id),
            trash: fetch.trash,
            sort: fetch.sort,
            order: fetch.order,
            cursor: fetch.cursor,
            fetch: fetch.fetch,
            category,
        },
    )
    .await
}

/// List all matching files across every folder owned by `actor` (for the
/// library views — Images, Music, Videos, Recent — when `scope=all`).
pub async fn list_all_files(
    db: &Db,
    actor: &Actor,
    params: ListChildrenParams<'_>,
) -> AppResult<Page<ListItem>> {
    let ListChildrenParams {
        parent_id: _,
        category,
        trash,
        page_size,
        sort,
        order,
        cursor,
    } = params;
    let category = match category {
        Some(value) => Some(Category::from_db_value(value)?),
        None => None,
    };
    let fetch_limit = i64::from(page_size) + PAGE_OVERFETCH_ROWS;
    let mut files = fetch_files_in_scope(
        db,
        actor,
        &FileScopeFetch {
            parent_id: None,
            trash,
            sort,
            order,
            cursor: cursor.as_ref(),
            fetch: fetch_limit,
            category,
        },
    )
    .await?;
    let has_more = files.len() > page_size as usize;
    files.truncate(page_size as usize);
    let next_page_token = if has_more {
        files.last().map(|file| {
            let value = match sort {
                NodeSortKey::CreatedAt => serde_json::json!(file.created_at),
                NodeSortKey::UpdatedAt => serde_json::json!(file.updated_at),
                NodeSortKey::Name => serde_json::json!(file.name),
                NodeSortKey::Size => serde_json::json!(file.size_bytes.unwrap_or(0)),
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
    let mut items: Vec<ListItem> = files
        .into_iter()
        .map(|file| ListItem::File(Box::new(file)))
        .collect();
    enrich_list_items(db, actor, &mut items, trash).await?;
    Ok(Page {
        items,
        next_page_token,
    })
}

/// Unified cursor listing of one folder's children (FR-F8): subfolders
/// plus files, merged by the sort key (default `(created_at, id)`
/// descending), so a concurrent mutation neither duplicates nor drops
/// entries (AC8). `parent_id` `None` lists the root folder. `category`
/// filters files only (D1: no filter means all files) — and when a
/// category filter is present, folders are never returned at all: a
/// filtered view (Music, Images, Videos) shows only files of that type,
/// so a folder can never leak into it (2026-12-09: empty folders were
/// appearing in the Music view because the folder query below ran
/// unconditionally). When `trash` is true, only trashed items
/// (`is_deleted != 0`) are listed, for the trash view; otherwise only
/// live items. Offset/limit pagination is never used here. The returned
/// items are enriched: `is_favorite` on files, `child_count` /
/// `size_bytes` on folders.
pub async fn list_children(
    db: &Db,
    actor: &Actor,
    params: ListChildrenParams<'_>,
) -> AppResult<Page<ListItem>> {
    let ListChildrenParams {
        parent_id,
        category,
        trash,
        page_size,
        sort,
        order,
        cursor,
    } = params;
    let category = match category {
        Some(value) => Some(Category::from_db_value(value)?),
        None => None,
    };
    let parent = match parent_id {
        Some(id) => {
            let folder = get_folder(db, actor, id).await?;
            if folder.is_deleted {
                return Err(AppError::NotFound);
            }
            folder
        }
        None => ensure_root_folder(db, &actor.user_id).await?,
    };
    let fetch = ChildrenFetch {
        parent_id: &parent.id,
        trash,
        sort,
        order,
        cursor: cursor.as_ref(),
        fetch: i64::from(page_size) + PAGE_OVERFETCH_ROWS,
    };
    // A category filter is a file-type view (Music/Images/Videos):
    // folders have no category, so they are never listed there. The
    // folder query is skipped entirely instead of filtering its rows
    // afterwards, so no client can ever receive a folder from a
    // filtered listing.
    let folder_rows: Vec<(FolderDto, i64)> = if category.is_some() {
        Vec::new()
    } else if sort == NodeSortKey::Size {
        fetch_folders_by_size(db, actor, &fetch).await?
    } else {
        fetch_folders(db, actor, &fetch)
            .await?
            .into_iter()
            .map(|folder| (folder, 0))
            .collect()
    };
    let files = fetch_files(db, actor, &fetch, category).await?;
    // Merge the two streams by (sort key, id), in the requested
    // direction. Each stream was fetched with one extra row, so the
    // merged top `page_size` is exact.
    let mut merged: Vec<(ListItem, SortKeyValue)> = Vec::new();
    for (folder, agg_size) in folder_rows {
        let key = match sort {
            NodeSortKey::CreatedAt => SortKeyValue::Num(folder.created_at),
            NodeSortKey::UpdatedAt => SortKeyValue::Num(folder.updated_at),
            NodeSortKey::Name => SortKeyValue::Text(folder.name.clone()),
            NodeSortKey::Size => SortKeyValue::Num(agg_size),
        };
        merged.push((ListItem::Folder(folder), key));
    }
    for file in files {
        let key = match sort {
            NodeSortKey::CreatedAt => SortKeyValue::Num(file.created_at),
            NodeSortKey::UpdatedAt => SortKeyValue::Num(file.updated_at),
            NodeSortKey::Name => SortKeyValue::Text(file.name.clone()),
            NodeSortKey::Size => SortKeyValue::Num(file.size_bytes.unwrap_or(0)),
        };
        merged.push((ListItem::File(Box::new(file)), key));
    }
    merged.sort_by(|a, b| {
        let ord = match order {
            SortOrder::Asc => a.1.cmp(&b.1),
            SortOrder::Desc => b.1.cmp(&a.1),
        };
        ord.then_with(|| match order {
            SortOrder::Asc => a.0.id().cmp(b.0.id()),
            SortOrder::Desc => b.0.id().cmp(a.0.id()),
        })
    });
    let has_more = merged.len() > page_size as usize;
    merged.truncate(page_size as usize);
    let next_page_token = if has_more {
        merged.last().map(|(item, key)| {
            let value = match key {
                SortKeyValue::Num(value) => serde_json::json!(value),
                SortKeyValue::Text(value) => serde_json::json!(value),
            };
            SortedCursor {
                key: value,
                id: item.id().to_string(),
            }
            .encode()
        })
    } else {
        None
    };
    let mut items: Vec<ListItem> = merged.into_iter().map(|(item, _)| item).collect();
    enrich_list_items(db, actor, &mut items, trash).await?;
    Ok(Page {
        items,
        next_page_token,
    })
}

/// Rename and/or move a file (FR-F5). `base_version` must equal the
/// file's metadata version (`FileDto.version`); a mismatch is a 409 and
/// the file is left untouched (no silent last-write-wins, AC5). The
/// check is enforced by a conditional UPDATE on the metadata version,
/// so two concurrent writers cannot both win. Note the metadata version
/// is separate from the content version: an overwrite does not change
/// it, so a rename after an overwrite is not a false conflict.
/// Lock contention on the UPDATE itself is also a 409: it means a
/// concurrent writer committed first, so the caller's base_version is
/// stale by the time the write lands.
pub async fn rename_or_move_file(
    db: &Db,
    actor: &Actor,
    meta: &RequestMeta,
    file_id: &str,
    new_name: Option<&str>,
    new_parent_id: Option<&str>,
    base_version: i64,
) -> AppResult<FileDto> {
    if new_name.is_none() && new_parent_id.is_none() {
        return Err(AppError::validation_failed("file.nothing_to_change"));
    }
    if let Some(name) = new_name {
        validate_name(name)?;
    }
    let file = get_file(db, actor, file_id).await?;
    if base_version != file.version {
        return Err(AppError::Conflict);
    }
    let target_name = new_name.unwrap_or(&file.name).to_string();
    let target_folder = match new_parent_id {
        Some(id) => {
            let folder = get_folder(db, actor, id).await?;
            if folder.is_deleted {
                return Err(AppError::NotFound);
            }
            folder.id
        }
        None => file.folder_id.clone(),
    };
    if target_name != file.name || target_folder != file.folder_id {
        let clash: Option<String> = sqlx::query_scalar(
            "SELECT id FROM files WHERE folder_id = ? AND owner_id = ? AND name = ? \
             AND is_deleted = 0 AND id <> ?",
        )
        .bind(&target_folder)
        .bind(&actor.user_id)
        .bind(&target_name)
        .bind(file_id)
        .fetch_optional(db.pool())
        .await?;
        if clash.is_some() {
            return Err(AppError::Conflict);
        }
    }
    let now_ms = now_epoch_ms();
    let current_version_id = file.current_version_id.clone();
    // Snapshot BEFORE opening the transaction (see `create_folder`):
    // the snapshot reads `files` through the pool while the transaction
    // below writes it. The event needs the pre-change name/path, which
    // is what a pre-transaction snapshot returns.
    let (name_snapshot, path_snapshot) = file_snapshot(db, file_id).await?;
    let mut tx = db.pool().begin().await?;
    let changed = match sqlx::query(
        "UPDATE files SET name = ?, folder_id = ?, metadata_version = metadata_version + 1, updated_at = ? \
         WHERE id = ? AND metadata_version = ?",
    )
    .bind(&target_name)
    .bind(&target_folder)
    .bind(now_ms)
    .bind(file_id)
    .bind(file.version)
    .execute(&mut *tx)
    .await
    {
        Ok(done) => done.rows_affected(),
        Err(err) if is_lock_contention(&err) => {
            // Lost the write race: a concurrent writer committed first.
            // The caller's base_version is stale, so this is a 409,
            // not a 500 (see `is_lock_contention`).
            tx.rollback().await?;
            return Err(AppError::Conflict);
        }
        Err(err) => return Err(err.into()),
    };
    if changed == 0 {
        // Another writer moved the metadata version meanwhile; roll back.
        tx.rollback().await?;
        return Err(AppError::Conflict);
    }
    if target_name != file.name {
        let mut event =
            ActivityEvent::file_action(&actor.user_id, "file.renamed", file_id, &target_name);
        event.file_name_snapshot = name_snapshot.clone();
        event.file_path_snapshot = path_snapshot.clone();
        event.version_id = current_version_id.clone();
        event.details = json!({"old_name": file.name, "new_name": target_name});
        apply_meta(&mut event, meta);
        crate::audit::record(&mut tx, &event).await?;
    }
    if target_folder != file.folder_id {
        let mut event =
            ActivityEvent::file_action(&actor.user_id, "file.moved", file_id, &target_name);
        event.file_name_snapshot = name_snapshot;
        event.file_path_snapshot = path_snapshot;
        event.version_id = current_version_id;
        event.details = json!({"old_folder_id": file.folder_id, "new_folder_id": target_folder});
        apply_meta(&mut event, meta);
        crate::audit::record(&mut tx, &event).await?;
    }
    tx.commit().await?;
    get_file(db, actor, file_id).await
}

/// Rename and/or move a folder (FR-F1, FR-F5). `base_version` must equal
/// the folder's `version` counter. A folder may never be moved into
/// itself or one of its descendants.
pub async fn rename_or_move_folder(
    db: &Db,
    actor: &Actor,
    meta: &RequestMeta,
    folder_id: &str,
    new_name: Option<&str>,
    new_parent_id: Option<&str>,
    base_version: i64,
) -> AppResult<FolderDto> {
    if new_name.is_none() && new_parent_id.is_none() {
        return Err(AppError::validation_failed("file.nothing_to_change"));
    }
    if let Some(name) = new_name {
        validate_name(name)?;
    }
    let folder = get_folder(db, actor, folder_id).await?;
    if folder.is_deleted {
        return Err(AppError::NotFound);
    }
    if folder.parent_id.is_none() {
        return Err(AppError::validation_failed("folder.cannot_move_root"));
    }
    if base_version != folder.version {
        return Err(AppError::Conflict);
    }
    let target_name = new_name.unwrap_or(&folder.name).to_string();
    let target_parent = match new_parent_id {
        Some(id) => {
            let parent = get_folder(db, actor, id).await?;
            if parent.is_deleted {
                return Err(AppError::NotFound);
            }
            parent.id
        }
        None => folder.parent_id.clone().unwrap_or_default(),
    };
    // Moving into itself or a descendant would create a cycle.
    if target_parent == folder.id || is_descendant_of(db, &target_parent, &folder.id).await? {
        return Err(AppError::validation_failed("folder.move_into_descendant"));
    }
    if target_name != folder.name || Some(target_parent.clone()) != folder.parent_id {
        let clash: Option<String> = sqlx::query_scalar(
            "SELECT id FROM folders WHERE parent_id = ? AND owner_id = ? AND name = ? \
             AND is_deleted = 0 AND id <> ?",
        )
        .bind(&target_parent)
        .bind(&actor.user_id)
        .bind(&target_name)
        .bind(folder_id)
        .fetch_optional(db.pool())
        .await?;
        if clash.is_some() {
            return Err(AppError::Conflict);
        }
    }
    let now_ms = now_epoch_ms();
    // Snapshot BEFORE opening the transaction (see `create_folder`):
    // the snapshot reads `folders` through the pool while the
    // transaction below writes it. The event needs the pre-change
    // name/path.
    let (name_snapshot, path_snapshot) = folder_snapshot(db, folder_id).await?;
    let mut tx = db.pool().begin().await?;
    let changed = match sqlx::query(
        "UPDATE folders SET name = ?, parent_id = ?, version = version + 1, updated_at = ? \
         WHERE id = ? AND version = ?",
    )
    .bind(&target_name)
    .bind(&target_parent)
    .bind(now_ms)
    .bind(folder_id)
    .bind(folder.version)
    .execute(&mut *tx)
    .await
    {
        Ok(done) => done.rows_affected(),
        Err(err) if is_lock_contention(&err) => {
            // Lost the write race: a concurrent writer committed first.
            // The caller's base_version is stale, so this is a 409,
            // not a 500 (see `is_lock_contention`).
            tx.rollback().await?;
            return Err(AppError::Conflict);
        }
        Err(err) => return Err(err.into()),
    };
    if changed == 0 {
        tx.rollback().await?;
        return Err(AppError::Conflict);
    }
    if target_name != folder.name {
        let mut event =
            ActivityEvent::file_action(&actor.user_id, "folder.renamed", folder_id, &target_name);
        event.target_type = Some("folder".to_string());
        event.target_id = Some(folder_id.to_string());
        event.file_id = None;
        event.file_name_snapshot = name_snapshot.clone();
        event.file_path_snapshot = path_snapshot.clone();
        event.details = json!({"old_name": folder.name, "new_name": target_name});
        apply_meta(&mut event, meta);
        crate::audit::record(&mut tx, &event).await?;
    }
    if Some(target_parent.clone()) != folder.parent_id {
        let mut event =
            ActivityEvent::file_action(&actor.user_id, "folder.moved", folder_id, &target_name);
        event.target_type = Some("folder".to_string());
        event.target_id = Some(folder_id.to_string());
        event.file_id = None;
        event.file_name_snapshot = name_snapshot;
        event.file_path_snapshot = path_snapshot;
        event.details = json!({"old_parent_id": folder.parent_id, "new_parent_id": target_parent});
        apply_meta(&mut event, meta);
        crate::audit::record(&mut tx, &event).await?;
    }
    tx.commit().await?;
    get_folder(db, actor, folder_id).await
}

/// One segment of a node's breadcrumb path (`GET /api/v1/nodes/{id}/path`,
/// Phase 1 item 1.6): the node itself plus every ancestor folder up to
/// the root, root first.
#[derive(Debug, Clone, Serialize)]
pub struct PathSegment {
    pub id: String,
    pub name: String,
    /// `"file"` or `"folder"`.
    pub kind: String,
}

/// Move a file or a folder to another parent (Phase 1 item 1.6,
/// `POST /api/v1/nodes/{id}/move`). `parent_id` `None` means the root
/// folder. Moving to the node's current parent is a no-op: the node is
/// returned unchanged, with no version bump and no audit event.
/// Otherwise this delegates to [`rename_or_move_file`] /
/// [`rename_or_move_folder`], so the same optimistic-concurrency,
/// name-clash, cycle and audit rules apply as a PATCH move.
pub async fn move_node(
    db: &Db,
    actor: &Actor,
    meta: &RequestMeta,
    id: &str,
    parent_id: Option<&str>,
    base_version: i64,
) -> AppResult<ListItem> {
    let target_parent = match parent_id {
        Some(id) => {
            let folder = get_folder(db, actor, id).await?;
            if folder.is_deleted {
                return Err(AppError::NotFound);
            }
            folder.id
        }
        None => ensure_root_folder(db, &actor.user_id).await?.id,
    };
    if let Ok(file) = get_file(db, actor, id).await {
        if file.folder_id == target_parent {
            return Ok(ListItem::File(Box::new(file)));
        }
        let moved = rename_or_move_file(
            db,
            actor,
            meta,
            id,
            None,
            Some(&target_parent),
            base_version,
        )
        .await?;
        return Ok(ListItem::File(Box::new(moved)));
    }
    let folder = get_folder(db, actor, id).await?;
    if folder.is_deleted {
        return Err(AppError::NotFound);
    }
    if folder.parent_id.as_deref() == Some(target_parent.as_str()) {
        return Ok(ListItem::Folder(folder));
    }
    let moved = rename_or_move_folder(
        db,
        actor,
        meta,
        id,
        None,
        Some(&target_parent),
        base_version,
    )
    .await?;
    Ok(ListItem::Folder(moved))
}

/// The breadcrumb path of a file or a folder (Phase 1 item 1.6,
/// `GET /api/v1/nodes/{id}/path`): the node itself plus every ancestor
/// folder up to the root, root first. The root folder is included
/// (named `Drive`). A corrupt tree (a missing parent, or a chain
/// deeper than [`FILE_PATH_MAX_DEPTH`]) is an internal error, not a
/// silent truncation.
pub async fn node_path(db: &Db, actor: &Actor, id: &str) -> AppResult<Vec<PathSegment>> {
    let mut segments: Vec<PathSegment> = Vec::new();
    let mut current_parent: Option<String>;
    if let Ok(file) = get_file(db, actor, id).await {
        current_parent = Some(file.folder_id.clone());
        segments.push(PathSegment {
            id: file.id,
            name: file.name,
            kind: NODE_KIND_FILE.to_string(),
        });
    } else {
        let folder = get_folder(db, actor, id).await?;
        if folder.is_deleted {
            return Err(AppError::NotFound);
        }
        current_parent = folder.parent_id.clone();
        segments.push(PathSegment {
            id: folder.id,
            name: folder.name,
            kind: NODE_KIND_FOLDER.to_string(),
        });
    }
    let mut depth: u32 = 0;
    while let Some(parent_id) = current_parent {
        if depth >= FILE_PATH_MAX_DEPTH {
            return Err(AppError::Internal);
        }
        depth += 1;
        let folder = get_folder(db, actor, &parent_id).await?;
        current_parent = folder.parent_id.clone();
        segments.push(PathSegment {
            id: folder.id,
            name: folder.name,
            kind: NODE_KIND_FOLDER.to_string(),
        });
    }
    segments.reverse();
    Ok(segments)
}

/// Whether `candidate_id` is a descendant of `ancestor_id` (walk up
/// from the candidate; `false` for the ancestor itself).
async fn is_descendant_of(db: &Db, candidate_id: &str, ancestor_id: &str) -> AppResult<bool> {
    let mut current: Option<String> = Some(candidate_id.to_string());
    let mut depth: u32 = 0;
    while let Some(id) = current {
        if id == ancestor_id {
            return Ok(true);
        }
        if depth >= crate::config::FILE_PATH_MAX_DEPTH {
            break;
        }
        depth += 1;
        let parent: Option<Option<String>> =
            sqlx::query_scalar("SELECT parent_id FROM folders WHERE id = ?")
                .bind(&id)
                .fetch_optional(db.pool())
                .await?;
        current = parent.flatten();
    }
    Ok(false)
}

/// All folder ids in the subtree rooted at `folder_id`, including the
/// root itself (recursive CTE).
async fn subtree_folder_ids(pool: &SqlitePool, folder_id: &str) -> AppResult<Vec<String>> {
    let rows: Vec<(String,)> = sqlx::query_as(
        "WITH RECURSIVE subtree(id) AS ( \
             SELECT id FROM folders WHERE id = ? \
             UNION ALL \
             SELECT f.id FROM folders f JOIN subtree s ON f.parent_id = s.id \
         ) SELECT id FROM subtree",
    )
    .bind(folder_id)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(|row| row.0).collect())
}

/// Trash a file (FR-F6): a delete-marker version becomes the current
/// version (same blob, one extra refcount) and the file is flagged
/// deleted. Restoring later creates a new content version pointing back
/// at the pre-trash blob.
pub async fn trash_file(
    db: &Db,
    actor: &Actor,
    meta: &RequestMeta,
    file_id: &str,
) -> AppResult<FileDto> {
    let file = get_file(db, actor, file_id).await?;
    let current_version_id = file.current_version_id.clone().ok_or(AppError::Conflict)?;
    let (blob_hash, size_bytes) = current_version_blob(db.pool(), &current_version_id).await?;
    let next_version = next_version_number(db.pool(), file_id).await?;
    let now_ms = now_epoch_ms();
    let marker_id = Id::new().to_string();
    // Snapshot BEFORE opening the transaction (see `create_folder`):
    // the snapshot reads `files` through the pool while the transaction
    // below writes it. Trash changes neither the name nor the path, so
    // the pre-transaction snapshot is the event's snapshot.
    let (name_snapshot, path_snapshot) = file_snapshot(db, file_id).await?;
    let mut tx = db.pool().begin().await?;
    sqlx::query(
        "INSERT INTO versions (id, file_id, version, owner_id, blob_hash, size_bytes, created_by, created_at, is_delete_marker) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, 1)",
    )
    .bind(&marker_id)
    .bind(file_id)
    .bind(next_version)
    .bind(&actor.user_id)
    .bind(&blob_hash)
    .bind(size_bytes)
    .bind(&actor.user_id)
    .bind(now_ms)
    .execute(&mut *tx)
    .await?;
    // The marker costs one refcount on the actor's own blob row (the
    // file belongs to the actor — `get_file` enforces ownership).
    sqlx::query("UPDATE blobs SET ref_count = ref_count + 1 WHERE hash = ? AND owner_id = ?")
        .bind(&blob_hash)
        .bind(&actor.user_id)
        .execute(&mut *tx)
        .await?;
    let changed = sqlx::query(
        "UPDATE files SET is_deleted = 1, deleted_at = ?, current_version_id = ?, \
         metadata_version = metadata_version + 1, updated_at = ? \
         WHERE id = ? AND current_version_id IS ?",
    )
    .bind(now_ms)
    .bind(&marker_id)
    .bind(now_ms)
    .bind(file_id)
    .bind(&current_version_id)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if changed == 0 {
        tx.rollback().await?;
        return Err(AppError::Conflict);
    }
    let mut event = ActivityEvent::file_action(&actor.user_id, "file.deleted", file_id, &file.name);
    event.file_name_snapshot = name_snapshot;
    event.file_path_snapshot = path_snapshot;
    event.version_id = Some(marker_id);
    apply_meta(&mut event, meta);
    crate::audit::record(&mut tx, &event).await?;
    tx.commit().await?;
    get_file_any_state(db.pool(), &actor.user_id, file_id)
        .await?
        .ok_or(AppError::NotFound)
}

/// Restore a trashed file (FR-F6). When the current version is a delete
/// marker, a new content version pointing at the pre-trash blob is
/// created; when the file was trashed as part of a folder trash (no
/// marker), only the flag is cleared.
pub async fn restore_file(
    db: &Db,
    actor: &Actor,
    meta: &RequestMeta,
    file_id: &str,
) -> AppResult<FileDto> {
    let file = get_file_any_state(db.pool(), &actor.user_id, file_id)
        .await?
        .ok_or(AppError::NotFound)?;
    if !file.is_deleted {
        return Err(AppError::Conflict);
    }
    let now_ms = now_epoch_ms();
    let current_version_id = file.current_version_id.clone().ok_or(AppError::Conflict)?;
    let is_marker: i64 = sqlx::query_scalar("SELECT is_delete_marker FROM versions WHERE id = ?")
        .bind(&current_version_id)
        .fetch_optional(db.pool())
        .await?
        .ok_or(AppError::Conflict)?;
    // Snapshot BEFORE opening the transaction (see `create_folder`):
    // the snapshot reads `files` through the pool while the transaction
    // below writes it. Restore changes neither the name nor the path.
    let (name_snapshot, path_snapshot) = file_snapshot(db, file_id).await?;
    let mut tx = db.pool().begin().await?;
    let mut restored_version_id: Option<String> = None;
    if is_marker != 0 {
        let previous: Option<(String, i64)> = sqlx::query_as(
            "SELECT blob_hash, size_bytes FROM versions \
             WHERE file_id = ? AND is_delete_marker = 0 \
             ORDER BY version DESC LIMIT 1",
        )
        .bind(file_id)
        .fetch_optional(&mut *tx)
        .await?;
        let (blob_hash, size_bytes) = previous.ok_or(AppError::Conflict)?;
        let next_version = next_version_number_in_tx(&mut tx, file_id).await?;
        let version_id = Id::new().to_string();
        sqlx::query(
            "INSERT INTO versions (id, file_id, version, owner_id, blob_hash, size_bytes, created_by, created_at, is_delete_marker) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, 0)",
        )
        .bind(&version_id)
        .bind(file_id)
        .bind(next_version)
        .bind(&actor.user_id)
        .bind(&blob_hash)
        .bind(size_bytes)
        .bind(&actor.user_id)
        .bind(now_ms)
        .execute(&mut *tx)
        .await?;
        sqlx::query("UPDATE blobs SET ref_count = ref_count + 1 WHERE hash = ? AND owner_id = ?")
            .bind(&blob_hash)
            .bind(&actor.user_id)
            .execute(&mut *tx)
            .await?;
        restored_version_id = Some(version_id);
    }
    let changed = match &restored_version_id {
        Some(version_id) => sqlx::query(
            "UPDATE files SET is_deleted = 0, deleted_at = NULL, current_version_id = ?, \
                 metadata_version = metadata_version + 1, updated_at = ? \
                 WHERE id = ? AND current_version_id IS ?",
        )
        .bind(version_id)
        .bind(now_ms)
        .bind(file_id)
        .bind(&current_version_id)
        .execute(&mut *tx)
        .await?
        .rows_affected(),
        None => sqlx::query(
            "UPDATE files SET is_deleted = 0, deleted_at = NULL, \
                 metadata_version = metadata_version + 1, updated_at = ? \
                 WHERE id = ? AND is_deleted = 1",
        )
        .bind(now_ms)
        .bind(file_id)
        .execute(&mut *tx)
        .await?
        .rows_affected(),
    };
    if changed == 0 {
        tx.rollback().await?;
        return Err(AppError::Conflict);
    }
    let mut event =
        ActivityEvent::file_action(&actor.user_id, "file.restored", file_id, &file.name);
    event.file_name_snapshot = name_snapshot;
    event.file_path_snapshot = path_snapshot;
    event.version_id = restored_version_id;
    apply_meta(&mut event, meta);
    crate::audit::record(&mut tx, &event).await?;
    tx.commit().await?;
    get_file(db, actor, file_id).await
}

/// Permanently delete a trashed file (FR-F6). Only allowed after the
/// trash-retention window ([`TRASH_RETENTION_DAYS`]); the file row and
/// its versions are removed, blob refcounts are decremented, and the
/// activity events survive (their `file_id` has no FK, FR-L2).
/// The file's thumbnails are removed from `thumbnail_store` after
/// the row commit (Phase 2 item 2.6) — derived files, so a failure
/// there is logged, never fatal: the hourly `prune_thumbnails`
/// sweep removes anything left behind.
pub async fn permanently_delete_file(
    db: &Db,
    actor: &Actor,
    meta: &RequestMeta,
    file_id: &str,
    thumbnail_store: &ThumbnailStore,
) -> AppResult<()> {
    let file = get_file_any_state(db.pool(), &actor.user_id, file_id)
        .await?
        .ok_or(AppError::NotFound)?;
    if !file.is_deleted {
        return Err(AppError::validation_failed("file.not_trashed"));
    }
    let deleted_at = file.deleted_at.unwrap_or(0);
    if now_epoch_ms() - deleted_at < TRASH_RETENTION_MS {
        return Err(AppError::Conflict);
    }
    // Snapshot BEFORE opening the transaction (see `create_folder`):
    // the snapshot reads `files` through the pool, and the transaction
    // below deletes the row. The snapshot is taken before any write
    // here, but keeping it outside the transaction removes the hazard
    // entirely.
    let (name_snapshot, path_snapshot) = file_snapshot(db, file_id).await?;
    let mut tx = db.pool().begin().await?;
    let mut event = ActivityEvent::file_action(&actor.user_id, "file.deleted", file_id, &file.name);
    event.file_name_snapshot = name_snapshot;
    event.file_path_snapshot = path_snapshot;
    event.details = json!({"permanent": true});
    apply_meta(&mut event, meta);
    crate::audit::record(&mut tx, &event).await?;
    decrement_file_refcounts(&mut tx, file_id).await?;
    sqlx::query("DELETE FROM files WHERE id = ?")
        .bind(file_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    // Derived files go after the row commit: deleting them first
    // would leave a live file thumbnail-less if the commit failed,
    // and a failed cleanup here must not report the delete itself
    // as failed — the orphan sweep covers leftovers.
    if let Err(err) = thumbnail_store.delete_all(file_id).await {
        tracing::warn!(file_id = %file_id, error = %err, "permanent delete: thumbnail cleanup failed, orphan sweep will retry");
    }
    Ok(())
}

/// Trash a folder and everything under it (FR-F1/FR-F6). The root folder
/// cannot be trashed. Descendant files are flagged only (no per-file
/// delete-marker versions — the folder event covers them); a file
/// trashed this way restores by clearing its flag.
pub async fn trash_folder(
    db: &Db,
    actor: &Actor,
    meta: &RequestMeta,
    folder_id: &str,
) -> AppResult<FolderDto> {
    let folder = get_folder(db, actor, folder_id).await?;
    if folder.is_deleted {
        return Err(AppError::Conflict);
    }
    if folder.parent_id.is_none() {
        return Err(AppError::validation_failed("folder.cannot_delete_root"));
    }
    let ids = subtree_folder_ids(db.pool(), folder_id).await?;
    let now_ms = now_epoch_ms();
    // Snapshot BEFORE opening the transaction (see `create_folder`):
    // the snapshot reads `folders` through the pool while the
    // transaction below writes it. Trash changes neither the name nor
    // the path.
    let (name_snapshot, path_snapshot) = folder_snapshot(db, folder_id).await?;
    let mut tx = db.pool().begin().await?;
    for id in &ids {
        sqlx::query(
            "UPDATE folders SET is_deleted = 1, deleted_at = ?, version = version + 1, updated_at = ? \
             WHERE id = ? AND is_deleted = 0",
        )
        .bind(now_ms)
        .bind(now_ms)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    }
    for id in &ids {
        sqlx::query(
            "UPDATE files SET is_deleted = 1, deleted_at = ?, updated_at = ? \
             WHERE folder_id = ? AND is_deleted = 0",
        )
        .bind(now_ms)
        .bind(now_ms)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    }
    let mut event =
        ActivityEvent::file_action(&actor.user_id, "folder.deleted", folder_id, &folder.name);
    event.target_type = Some("folder".to_string());
    event.target_id = Some(folder_id.to_string());
    event.file_id = None;
    event.file_name_snapshot = name_snapshot;
    event.file_path_snapshot = path_snapshot;
    apply_meta(&mut event, meta);
    crate::audit::record(&mut tx, &event).await?;
    tx.commit().await?;
    get_folder(db, actor, folder_id).await
}

/// Restore a trashed folder and everything under it (FR-F6). The parent
/// must not itself be trashed — restore the parent first.
pub async fn restore_folder(
    db: &Db,
    actor: &Actor,
    meta: &RequestMeta,
    folder_id: &str,
) -> AppResult<FolderDto> {
    let folder = get_folder(db, actor, folder_id).await?;
    if !folder.is_deleted {
        return Err(AppError::Conflict);
    }
    if let Some(parent_id) = &folder.parent_id {
        let parent = get_folder(db, actor, parent_id).await?;
        if parent.is_deleted {
            return Err(AppError::Conflict);
        }
    }
    let ids = subtree_folder_ids(db.pool(), folder_id).await?;
    let now_ms = now_epoch_ms();
    // Snapshot BEFORE opening the transaction (see `create_folder`):
    // the snapshot reads `folders` through the pool while the
    // transaction below writes it. Restore changes neither the name
    // nor the path.
    let (name_snapshot, path_snapshot) = folder_snapshot(db, folder_id).await?;
    let mut tx = db.pool().begin().await?;
    for id in &ids {
        sqlx::query(
            "UPDATE folders SET is_deleted = 0, deleted_at = NULL, updated_at = ? \
             WHERE id = ? AND is_deleted = 1",
        )
        .bind(now_ms)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    }
    for id in &ids {
        sqlx::query(
            "UPDATE files SET is_deleted = 0, deleted_at = NULL, updated_at = ? \
             WHERE folder_id = ? AND is_deleted = 1",
        )
        .bind(now_ms)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    }
    // Files trashed individually (with a delete marker) stay trashed:
    // the flag-clear above only touches files whose current version is
    // not a marker. Re-flag exactly those, using the subtree ids
    // collected in Rust (SQLite does not allow WITH inside a subquery).
    if !ids.is_empty() {
        // Built with `QueryBuilder`: the `IN (...)` list holds one bound
        // parameter per id — the count varies, but no id is ever
        // interpolated into the SQL text.
        let mut builder = sqlx::QueryBuilder::new("UPDATE files SET is_deleted = 1, deleted_at = ");
        builder.push_bind(now_ms);
        builder.push(
            " WHERE id IN (SELECT f.id FROM files f JOIN versions v \
             ON v.id = f.current_version_id \
             WHERE v.is_delete_marker = 1 AND f.folder_id IN (",
        );
        for (index, id) in ids.iter().enumerate() {
            if index > 0 {
                builder.push(", ");
            }
            builder.push_bind(id);
        }
        builder.push("))");
        builder.build().execute(&mut *tx).await?;
    }
    let mut event =
        ActivityEvent::file_action(&actor.user_id, "folder.restored", folder_id, &folder.name);
    event.target_type = Some("folder".to_string());
    event.target_id = Some(folder_id.to_string());
    event.file_id = None;
    event.file_name_snapshot = name_snapshot;
    event.file_path_snapshot = path_snapshot;
    apply_meta(&mut event, meta);
    crate::audit::record(&mut tx, &event).await?;
    tx.commit().await?;
    get_folder(db, actor, folder_id).await
}

/// Permanently delete a trashed folder and everything under it (FR-F6).
/// Only allowed after the trash-retention window; blob refcounts are
/// decremented for every version of every deleted file, and every
/// deleted file's thumbnails are removed from `thumbnail_store`
/// after the commit (Phase 2 item 2.6 — same terms as
/// [`permanently_delete_file`]).
pub async fn permanently_delete_folder(
    db: &Db,
    actor: &Actor,
    meta: &RequestMeta,
    folder_id: &str,
    thumbnail_store: &ThumbnailStore,
) -> AppResult<()> {
    let folder = get_folder(db, actor, folder_id).await?;
    if !folder.is_deleted {
        return Err(AppError::validation_failed("file.not_trashed"));
    }
    if folder.parent_id.is_none() {
        return Err(AppError::validation_failed("folder.cannot_delete_root"));
    }
    let deleted_at = folder.deleted_at.unwrap_or(0);
    if now_epoch_ms() - deleted_at < TRASH_RETENTION_MS {
        return Err(AppError::Conflict);
    }
    let ids = subtree_folder_ids(db.pool(), folder_id).await?;
    // Snapshot BEFORE opening the transaction (see `create_folder`):
    // the snapshot reads `folders` through the pool, and the
    // transaction below deletes those rows. The snapshot is taken
    // before any write here, but keeping it outside the transaction
    // removes the hazard entirely.
    let (name_snapshot, path_snapshot) = folder_snapshot(db, folder_id).await?;
    let mut tx = db.pool().begin().await?;
    let mut event =
        ActivityEvent::file_action(&actor.user_id, "folder.deleted", folder_id, &folder.name);
    event.target_type = Some("folder".to_string());
    event.target_id = Some(folder_id.to_string());
    event.file_id = None;
    event.file_name_snapshot = name_snapshot;
    event.file_path_snapshot = path_snapshot;
    event.details = json!({"permanent": true});
    apply_meta(&mut event, meta);
    crate::audit::record(&mut tx, &event).await?;
    // Collect every deleted file id first: the rows are gone after
    // the commit below, and the thumbnail cleanup needs the ids.
    let mut deleted_file_ids: Vec<String> = Vec::new();
    for folder_id in &ids {
        let file_ids: Vec<(String,)> = sqlx::query_as("SELECT id FROM files WHERE folder_id = ?")
            .bind(folder_id)
            .fetch_all(&mut *tx)
            .await?;
        for (file_id,) in file_ids {
            decrement_file_refcounts(&mut tx, &file_id).await?;
            deleted_file_ids.push(file_id);
        }
        sqlx::query("DELETE FROM files WHERE folder_id = ?")
            .bind(folder_id)
            .execute(&mut *tx)
            .await?;
    }
    for folder_id in &ids {
        sqlx::query("DELETE FROM folders WHERE id = ?")
            .bind(folder_id)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    for file_id in deleted_file_ids {
        if let Err(err) = thumbnail_store.delete_all(&file_id).await {
            tracing::warn!(file_id = %file_id, error = %err, "permanent delete: thumbnail cleanup failed, orphan sweep will retry");
        }
    }
    Ok(())
}

/// What a download needs: the blob address, its size, the stored
/// detected MIME type (never the extension, FR-F9) and the ETag.
#[derive(Debug, Clone)]
pub struct DownloadTarget {
    pub file_id: String,
    pub name: String,
    pub detected_mime: Option<String>,
    pub blob_hash: String,
    pub size_bytes: u64,
    /// Quoted BLAKE3 hex, e.g. `"<hex>"` — the ETag for `If-Range`.
    pub etag: String,
}

/// Resolve a file for download (FR-F4, FR-F7): owned, not trashed, with
/// a real content version. A `mime_mismatch` file is never served as its
/// claimed type — the caller uses `detected_mime` (or
/// `application/octet-stream` when detection has not run yet, which is
/// Stream 4's classification step).
pub async fn load_download(db: &Db, actor: &Actor, file_id: &str) -> AppResult<DownloadTarget> {
    load_download_variant(db, actor, file_id, None).await
}

/// Like [`load_download`], but `variant = "compressed"` serves the
/// latest compression report's derived blob for the file's current
/// version instead of the original (FR-F7): the blob address and size
/// come from the report and the ETag is the quoted compressed hash.
/// When no report exists (or it has no compressed blob — e.g. the
/// original was already smaller), the original is served, so a
/// `?variant=compressed` request never 404s for lack of a derived copy.
pub async fn load_download_variant(
    db: &Db,
    actor: &Actor,
    file_id: &str,
    variant: Option<&str>,
) -> AppResult<DownloadTarget> {
    let file = get_file(db, actor, file_id).await?;
    let version_id = file.current_version_id.clone().ok_or(AppError::NotFound)?;
    let is_marker: i64 = sqlx::query_scalar("SELECT is_delete_marker FROM versions WHERE id = ?")
        .bind(&version_id)
        .fetch_optional(db.pool())
        .await?
        .ok_or(AppError::NotFound)?;
    if is_marker != 0 {
        return Err(AppError::NotFound);
    }
    let (blob_hash, size_bytes) = current_version_blob(db.pool(), &version_id).await?;
    let mut target = DownloadTarget {
        file_id: file.id,
        name: file.name,
        detected_mime: file.detected_mime,
        blob_hash: blob_hash.clone(),
        size_bytes: u64::try_from(size_bytes).unwrap_or(0),
        etag: format!("\"{blob_hash}\""),
    };
    if variant == Some("compressed")
        && let Some(report) = find_report_for_version(db.pool(), file_id, &version_id).await?
        && let Some(compressed_hash) = report.compressed_blob_hash
    {
        target.blob_hash = compressed_hash.clone();
        target.size_bytes = report.compressed_size_bytes;
        target.etag = format!("\"{compressed_hash}\"");
    }
    Ok(target)
}

/// One live file inside a folder download, with the path it takes
/// inside the ZIP archive (relative to the downloaded folder).
#[derive(Debug, Clone)]
pub struct FolderZipEntry {
    /// Archive path, e.g. `sub/note.txt` (forward slashes only).
    pub path: String,
    /// BLAKE3 hash of the file's current version.
    pub blob_hash: String,
    /// Size in bytes of the file's current version.
    pub size_bytes: u64,
}

/// Collect the live files of a folder subtree for a ZIP download
/// (FR-F10): the folder's name plus one entry per live file, recursive,
/// current versions only. Returns `(folder_name, entries)` with entries
/// sorted by archive path, so the archive is deterministic.
///
/// Access: the folder must belong to `actor` (another owner's id is
/// `NotFound`, as everywhere else); every entry is that owner's live
/// file in the subtree. Nothing live is skipped silently: trashed files
/// (`is_deleted`) and files whose current version is a delete marker
/// are not live content, so the query excludes them — a folder whose
/// subtree holds no live file produces a valid empty archive.
/// Subfolders that hold no live file contribute no entry (their
/// structure survives through the paths of the files they contain).
pub async fn collect_folder_zip_entries(
    db: &Db,
    actor: &Actor,
    folder_id: &str,
) -> AppResult<(String, Vec<FolderZipEntry>)> {
    let folder = get_folder(db, actor, folder_id).await?;
    if folder.is_deleted {
        return Err(AppError::NotFound);
    }
    let ids = subtree_folder_ids(db.pool(), folder_id).await?;
    // Folder names + parents for the whole subtree, in two bulk
    // queries. Both `IN (...)` lists hold one bound parameter per id —
    // no id is ever interpolated into the SQL text (same shape as the
    // restore path's `IN` list).
    let mut folder_builder =
        sqlx::QueryBuilder::new("SELECT id, parent_id, name FROM folders WHERE owner_id = ");
    folder_builder.push_bind(&actor.user_id);
    folder_builder.push(" AND id IN (");
    for (index, id) in ids.iter().enumerate() {
        if index > 0 {
            folder_builder.push(", ");
        }
        folder_builder.push_bind(id);
    }
    folder_builder.push(")");
    let folder_rows: Vec<(String, Option<String>, String)> =
        folder_builder.build_query_as().fetch_all(db.pool()).await?;
    let mut folder_names: HashMap<&str, &str> = HashMap::new();
    let mut folder_parents: HashMap<&str, Option<&str>> = HashMap::new();
    for (id, parent_id, name) in &folder_rows {
        folder_names.insert(id.as_str(), name.as_str());
        folder_parents.insert(id.as_str(), parent_id.as_deref());
    }
    let mut file_builder = sqlx::QueryBuilder::new(
        "SELECT f.folder_id, f.name, v.blob_hash, v.size_bytes \
         FROM files f JOIN versions v ON v.id = f.current_version_id \
         WHERE f.owner_id = ",
    );
    file_builder.push_bind(&actor.user_id);
    file_builder.push(" AND f.is_deleted = 0 AND v.is_delete_marker = 0 AND f.folder_id IN (");
    for (index, id) in ids.iter().enumerate() {
        if index > 0 {
            file_builder.push(", ");
        }
        file_builder.push_bind(id);
    }
    file_builder.push(") ORDER BY f.folder_id, f.name");
    let file_rows: Vec<(String, String, String, i64)> =
        file_builder.build_query_as().fetch_all(db.pool()).await?;
    let mut entries = Vec::with_capacity(file_rows.len());
    for (file_folder_id, file_name, blob_hash, size_bytes) in file_rows {
        let relative_dir =
            relative_folder_path(&folder_parents, &folder_names, &file_folder_id, folder_id)?;
        let path = if relative_dir.is_empty() {
            file_name
        } else {
            format!("{relative_dir}/{file_name}")
        };
        entries.push(FolderZipEntry {
            path,
            blob_hash,
            size_bytes: u64::try_from(size_bytes).unwrap_or(0),
        });
    }
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    Ok((folder.name, entries))
}

/// Path of `folder_id` relative to `root_id`, as `/`-joined folder
/// names (`""` for the root itself). Walks up through `parents`; a walk
/// that never reaches the root (or exceeds `FILE_PATH_MAX_DEPTH`) is
/// a corrupt tree and fails `Internal` rather than producing an archive
/// path that escapes the downloaded folder.
fn relative_folder_path(
    parents: &HashMap<&str, Option<&str>>,
    names: &HashMap<&str, &str>,
    folder_id: &str,
    root_id: &str,
) -> AppResult<String> {
    let mut parts: Vec<&str> = Vec::new();
    let mut current = folder_id;
    let mut depth: u32 = 0;
    while current != root_id {
        if depth >= crate::config::FILE_PATH_MAX_DEPTH {
            return Err(AppError::Internal);
        }
        depth += 1;
        let name = *names.get(current).ok_or(AppError::Internal)?;
        parts.push(name);
        current = parents
            .get(current)
            .copied()
            .flatten()
            .ok_or(AppError::Internal)?;
    }
    parts.reverse();
    Ok(parts.join("/"))
}

/// Write a folder ZIP archive to `zip_path` (FR-F10, NFR-P2).
///
/// Synchronous and blocking: run it from `spawn_blocking`, never on the
/// async runtime. The archive is written to a disk file — never
/// buffered in RAM — so a multi-GB folder costs constant memory; the
/// caller streams the finished file to the client and deletes it
/// afterwards. Entries are stored (`Stored`, no re-compression: folder
/// contents are usually already-compressed media, and re-encoding them
/// would burn CPU for no saving). Blob bytes are copied straight from
/// the content-addressed blob files (`LocalBlobStore::path_for`) with
/// `std::io::copy`, one file at a time, so only one chunk is in memory
/// at once. A blob that is missing from disk is `Internal` (a live
/// version must always have its blob); the partial archive is left for
/// the caller to delete.
pub fn write_folder_zip(
    zip_path: &Path,
    blobs: &LocalBlobStore,
    entries: &[FolderZipEntry],
) -> AppResult<()> {
    let file = std::fs::File::create(zip_path)?;
    let mut zip = zip::ZipWriter::new(file);
    for entry in entries {
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        zip.start_file(&entry.path, options)
            .map_err(map_zip_error)?;
        let mut blob = std::fs::File::open(blobs.path_for(&entry.blob_hash)?)?;
        std::io::copy(&mut blob, &mut zip).map_err(map_zip_error)?;
    }
    zip.finish().map_err(map_zip_error)?;
    Ok(())
}

/// Map an I/O or `zip`-crate error from folder-ZIP writing to
/// [`AppError::Internal`], logging the cause server-side. The error text
/// never reaches the client (NFR-S6). `std::io::copy` yields
/// `std::io::Error` while `ZipWriter` yields `ZipError`; both implement
/// `std::error::Error`, so one mapper covers both call sites.
fn map_zip_error(err: impl std::error::Error) -> AppError {
    tracing::error!(error = %err, "folder zip write failed");
    AppError::Internal
}

/// The outcome of parsing an HTTP `Range` header against a known size
/// (FR-F4). A malformed or multi-range header is ignored (full response)
/// per RFC 9110 §13.2.1; only a well-formed single range that cannot be
/// satisfied is a 416.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RangeOutcome {
    /// Serve the whole file (200).
    Full,
    /// Serve bytes `start..=end` inclusive (206).
    Ranged { start: u64, end: u64 },
    /// No satisfiable range (416 + `Content-Range: bytes */size`).
    Unsatisfiable,
}

/// Parse a `Range` header value. Pure function, unit-tested below.
pub fn parse_range(header: Option<&str>, size: u64) -> RangeOutcome {
    let Some(header) = header else {
        return RangeOutcome::Full;
    };
    let Some(spec) = header.strip_prefix("bytes=") else {
        return RangeOutcome::Full;
    };
    if spec.contains(',') {
        // Multi-range: not supported; ignore the header (full response).
        return RangeOutcome::Full;
    }
    let (start_part, end_part) = match spec.split_once('-') {
        Some(parts) => parts,
        None => return RangeOutcome::Full,
    };
    if start_part.is_empty() {
        // Suffix range: `bytes=-N` (last N bytes).
        let Ok(suffix) = end_part.parse::<u64>() else {
            return RangeOutcome::Full;
        };
        if suffix == 0 || size == 0 {
            return RangeOutcome::Unsatisfiable;
        }
        let start = size.saturating_sub(suffix);
        return RangeOutcome::Ranged {
            start,
            end: size - 1,
        };
    }
    let Ok(start) = start_part.parse::<u64>() else {
        return RangeOutcome::Full;
    };
    if end_part.is_empty() {
        // Open range: `bytes=A-`.
        if start >= size {
            return RangeOutcome::Unsatisfiable;
        }
        return RangeOutcome::Ranged {
            start,
            end: size - 1,
        };
    }
    let Ok(end) = end_part.parse::<u64>() else {
        return RangeOutcome::Full;
    };
    if start >= size || start > end {
        return RangeOutcome::Unsatisfiable;
    }
    RangeOutcome::Ranged {
        start,
        end: end.min(size - 1),
    }
}

/// Classification of one file, computed once at upload by Stream 4's
/// media service (FR-D2, FR-D6) and stored here. Stream 3 never computes
/// it: the upload path stores `category = other` and no detected MIME
/// until Stream 4 fills this in, and downloads fall back to
/// `application/octet-stream` in the meantime (never the extension).
#[derive(Debug, Clone, Default)]
pub struct Classification {
    pub detected_mime: Option<String>,
    pub extension_mime: Option<String>,
    pub category: Category,
    pub mime_mismatch: bool,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub duration_secs: Option<f64>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub title: Option<String>,
    pub track_no: Option<i64>,
    pub date_taken: Option<i64>,
    pub has_gps: bool,
    /// GPS latitude in decimal degrees (-90..=90), if EXIF carried one.
    pub gps_latitude: Option<f64>,
    /// GPS longitude in decimal degrees (-180..=180), if EXIF carried one.
    pub gps_longitude: Option<f64>,
    /// EXIF orientation (1–8), if EXIF carried a valid one.
    pub orientation: Option<i64>,
    /// EXIF camera (`Make Model`), if EXIF carried one.
    pub camera: Option<String>,
    /// Video codec fourcc (e.g. `avc1`), stored verbatim.
    pub codec: Option<String>,
    /// Whether embedded artwork was extracted — audio cover art
    /// (item 2.4) or video cover art (item 2.3).
    pub has_artwork: bool,
}

/// Store Stream 4's classification for a file (cross-stream contract).
/// `NotFound` when the file does not exist or belongs to someone else.
pub async fn apply_classification(
    db: &Db,
    actor: &Actor,
    file_id: &str,
    classification: &Classification,
) -> AppResult<()> {
    let changed = sqlx::query(
        "UPDATE files SET detected_mime = ?, extension_mime = ?, category = ?, \
         mime_mismatch = ?, width = ?, height = ?, duration_secs = ?, artist = ?, \
         album = ?, title = ?, track_no = ?, date_taken = ?, has_gps = ?, \
         gps_latitude = ?, gps_longitude = ?, orientation = ?, camera = ?, \
         codec = ?, has_artwork = ?, updated_at = ? \
         WHERE id = ? AND owner_id = ?",
    )
    .bind(&classification.detected_mime)
    .bind(&classification.extension_mime)
    .bind(classification.category.as_str())
    .bind(i64::from(classification.mime_mismatch))
    .bind(classification.width)
    .bind(classification.height)
    .bind(classification.duration_secs)
    .bind(&classification.artist)
    .bind(&classification.album)
    .bind(&classification.title)
    .bind(classification.track_no)
    .bind(classification.date_taken)
    .bind(i64::from(classification.has_gps))
    .bind(classification.gps_latitude)
    .bind(classification.gps_longitude)
    .bind(classification.orientation)
    .bind(&classification.camera)
    .bind(&classification.codec)
    .bind(i64::from(classification.has_artwork))
    .bind(now_epoch_ms())
    .bind(file_id)
    .bind(&actor.user_id)
    .execute(db.pool())
    .await?
    .rows_affected();
    if changed == 0 {
        return Err(AppError::NotFound);
    }
    Ok(())
}

/// Result of promoting a completed upload into a durable file
/// (FR-F2/FR-E2): the file exists only after this returns `Ok`.
#[derive(Debug, Clone)]
pub struct CompletedUpload {
    pub file_id: String,
    pub version_id: String,
    pub blob_hash: String,
    pub size_bytes: u64,
    /// `false` when the bytes overwrote an existing file (new version).
    pub is_new_file: bool,
    /// `true` when the blob already existed for this user (per-user
    /// dedup hit, FR-V2). Another user's identical bytes never set
    /// this: dedup is scoped to the uploading user.
    pub deduped: bool,
}

/// Promote a fully-received staging file into content-addressed storage
/// and create (or version) the durable file (FR-F2, FR-F3, FR-V1, FR-V2,
/// NFR-R2/R3).
///
/// Steps, in order: stream-hash the staging file (BLAKE3 + SHA-256, one
/// pass, constant memory); verify the byte count and, when the client
/// supplied one, the SHA-256; enforce quota; store the blob; then, in
/// one transaction, insert-or-increment the caller's blob refcount and
/// create the file version + audit event. Background jobs
/// (`compress`, `extract_text`, `thumbnails`) are enqueued after the
/// commit — Streams 4/6 own those handlers; a failed enqueue is logged
/// and never fails the upload. The staging file is removed on every path
/// (success or failure). Uploading the same name twice creates a new
/// version of the same file, never a second file row.
///
/// Dedup is per-user (FR-V2, decision D-10): the blob is always written
/// and always counts against the uploader's quota, even when another
/// user already stored identical bytes. Skipping the write on a
/// cross-user hit would leak the other user's file existence through
/// upload speed, so there is deliberately no existence shortcut here —
/// the per-user row (`finalize_transaction`) is what dedups, and only
/// within one user.
#[allow(clippy::too_many_arguments)]
pub async fn finalize_upload(
    db: &Db,
    blobs: &impl BlobStore,
    jobs: &JobQueue,
    actor: &Actor,
    meta: &RequestMeta,
    folder_id: Option<&str>,
    name: &str,
    staging_path: &Path,
    declared_size: u64,
    expected_sha256_hex: Option<&str>,
) -> AppResult<CompletedUpload> {
    validate_name(name)?;
    let outcome = finalize_upload_inner(
        db,
        blobs,
        jobs,
        actor,
        meta,
        folder_id,
        name,
        staging_path,
        declared_size,
        expected_sha256_hex,
    )
    .await;
    // The staging file is owned by this function on every path.
    let _ = tokio::fs::remove_file(staging_path).await;
    outcome
}

#[allow(clippy::too_many_arguments)]
async fn finalize_upload_inner(
    db: &Db,
    blobs: &impl BlobStore,
    jobs: &JobQueue,
    actor: &Actor,
    meta: &RequestMeta,
    folder_id: Option<&str>,
    name: &str,
    staging_path: &Path,
    declared_size: u64,
    expected_sha256_hex: Option<&str>,
) -> AppResult<CompletedUpload> {
    let folder = match folder_id {
        Some(id) => {
            let folder = get_folder(db, actor, id).await?;
            if folder.is_deleted {
                return Err(AppError::NotFound);
            }
            folder
        }
        None => ensure_root_folder(db, &actor.user_id).await?,
    };
    // No size cap is enforced here: the multipart route enforces
    // SMALL_UPLOAD_MAX_BYTES while streaming, and tus creation enforces
    // TUS_MAX_UPLOAD_BYTES — this function serves both paths.
    let (blob_hash, sha256_hex, counted) = hash_staging_file(staging_path).await?;
    if counted != declared_size {
        return Err(AppError::validation_failed("upload.size_mismatch"));
    }
    if let Some(expected) = expected_sha256_hex
        && !constant_time_eq_hex(&sha256_hex, expected)
    {
        return Err(AppError::validation_failed("upload.checksum_mismatch"));
    }
    // Quota (FR-V4): every upload counts its full size against the
    // uploader's quota. Dedup is per-user (FR-V2), so another user's
    // identical bytes never make this upload free — and the blob is
    // always written below, never skipped on a cross-user hit.
    let quota: Option<Option<i64>> =
        sqlx::query_scalar("SELECT quota_bytes FROM users WHERE id = ?")
            .bind(&actor.user_id)
            .fetch_optional(db.pool())
            .await?;
    if let Some(Some(quota_bytes)) = quota {
        let quota_bytes = u64::try_from(quota_bytes).unwrap_or(0);
        let used = current_usage_bytes(db, &actor.user_id).await?;
        if used.saturating_add(counted) > quota_bytes {
            return Err(AppError::PayloadTooLarge);
        }
    }
    let file = tokio::fs::File::open(staging_path).await?;
    blobs.put(&blob_hash, Box::pin(file)).await?;
    // One transaction: blob refcount + file version + audit event. On a
    // lost version-number race (UNIQUE constraint) the whole transaction
    // rolls back — including the refcount bump — and is retried.
    let mut attempt: u32 = 0;
    let completed = loop {
        attempt += 1;
        match finalize_transaction(
            db,
            actor,
            meta,
            &folder,
            name,
            &blob_hash,
            &sha256_hex,
            counted,
        )
        .await
        {
            Ok(completed) => break completed,
            // The transaction signals a lost version-number race with
            // this detail key (see finalize_transaction); the rollback
            // already undid its refcount bump, so retrying is safe.
            Err(err)
                if err.message_key() == "upload.version_conflict"
                    && attempt < VERSION_INSERT_MAX_ATTEMPTS =>
            {
                continue;
            }
            Err(err) if err.message_key() == "upload.version_conflict" => {
                return Err(AppError::Conflict);
            }
            Err(err) => return Err(err),
        }
    };
    // Synchronous classification (best-effort): sniff the first bytes
    // of the staged file now, so the listing shows a detected MIME /
    // category immediately instead of waiting for the background jobs.
    // The jobs re-classify from the full bytes anyway, and a failure
    // here is logged, never fatal to the upload.
    classify_staged_file(db, actor, &completed.file_id, name, staging_path).await;
    // Background jobs, after the commit (cross-stream contract: enqueue
    // by kind string; Streams 4/6 own the handlers).
    let payload = json!({
        "file_id": completed.file_id,
        "version_id": completed.version_id,
        "blob_hash": completed.blob_hash,
    });
    for kind in [JobKind::Compress, JobKind::ExtractText, JobKind::Thumbnails] {
        if let Err(err) = jobs
            .enqueue_owned(kind, payload.clone(), Some(&actor.user_id))
            .await
        {
            tracing::error!(error = %err, kind = kind.as_str(), "failed to enqueue post-upload job");
        }
    }
    Ok(completed)
}

#[allow(clippy::too_many_arguments)]
async fn finalize_transaction(
    db: &Db,
    actor: &Actor,
    meta: &RequestMeta,
    folder: &FolderDto,
    name: &str,
    blob_hash: &str,
    sha256_hex: &str,
    size_bytes: u64,
) -> AppResult<CompletedUpload> {
    let now_ms = now_epoch_ms();
    // Snapshot BEFORE opening the transaction (see `create_folder`):
    // keep every pool read outside the write transaction, even though
    // this transaction never writes `folders`. The destination folder
    // is unchanged by the upload, so the snapshot is the same.
    let (_, parent_path) = folder_snapshot(db, &folder.id).await?;
    let mut tx = db.pool().begin().await?;
    // Per-user dedup (FR-V2): the blob row is keyed by (owner_id,
    // hash), so a second upload of the same bytes by the same user
    // bumps this user's refcount, while another user's identical bytes
    // get their own row. `deduped` is therefore per-user too.
    let ref_count: i64 = sqlx::query_scalar(
        "INSERT INTO blobs (owner_id, hash, size_bytes, ref_count, sha256, created_at) \
         VALUES (?, ?, ?, 1, ?, ?) \
         ON CONFLICT(owner_id, hash) DO UPDATE SET ref_count = ref_count + 1 \
         RETURNING ref_count",
    )
    .bind(&actor.user_id)
    .bind(blob_hash)
    .bind(i64::try_from(size_bytes).unwrap_or(i64::MAX))
    .bind(sha256_hex)
    .bind(now_ms)
    .fetch_one(&mut *tx)
    .await?;
    let deduped = ref_count > 1;
    let existing: Option<(String, Option<String>)> = sqlx::query_as(
        "SELECT id, current_version_id FROM files \
         WHERE owner_id = ? AND folder_id = ? AND name = ? AND is_deleted = 0 LIMIT 1",
    )
    .bind(&actor.user_id)
    .bind(&folder.id)
    .bind(name)
    .fetch_optional(&mut *tx)
    .await?;
    let (file_id, is_new_file) = match &existing {
        Some((id, _)) => (id.clone(), false),
        None => (Id::new().to_string(), true),
    };
    if is_new_file {
        sqlx::query(
            "INSERT INTO files (id, folder_id, owner_id, name, category, mime_mismatch, has_gps, \
             is_deleted, search_content, search_indexed, created_at, updated_at) \
             VALUES (?, ?, ?, ?, 'other', 0, 0, 0, '', 0, ?, ?)",
        )
        .bind(&file_id)
        .bind(&folder.id)
        .bind(&actor.user_id)
        .bind(name)
        .bind(now_ms)
        .bind(now_ms)
        .execute(&mut *tx)
        .await?;
    }
    let next_version = next_version_number_in_tx(&mut tx, &file_id).await?;
    let version_id = Id::new().to_string();
    let inserted = sqlx::query(
        "INSERT INTO versions (id, file_id, version, owner_id, blob_hash, size_bytes, created_by, created_at, is_delete_marker) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, 0)",
    )
    .bind(&version_id)
    .bind(&file_id)
    .bind(next_version)
    .bind(&actor.user_id)
    .bind(blob_hash)
    .bind(i64::try_from(size_bytes).unwrap_or(i64::MAX))
    .bind(&actor.user_id)
    .bind(now_ms)
    .execute(&mut *tx)
    .await;
    if let Err(sqlx::Error::Database(db_err)) = &inserted
        && db_err.code().as_deref() == Some(SQLITE_UNIQUE_CONSTRAINT_CODE)
    {
        // Lost a version-number race to a concurrent upload of the
        // same file: roll back (undoing the refcount bump) and let
        // the caller retry with a fresh MAX(version).
        tx.rollback().await?;
        return Err(AppError::validation_failed("upload.version_conflict"));
    }
    inserted?;
    sqlx::query("UPDATE files SET current_version_id = ?, updated_at = ? WHERE id = ?")
        .bind(&version_id)
        .bind(now_ms)
        .bind(&file_id)
        .execute(&mut *tx)
        .await?;
    let path = match parent_path {
        Some(prefix) => format!("{prefix}/{name}"),
        None => name.to_string(),
    };
    let mut event = ActivityEvent::file_action(&actor.user_id, "file.uploaded", &file_id, name);
    event.file_path_snapshot = Some(path);
    event.version_id = Some(version_id.clone());
    event.details = json!({"size_bytes": size_bytes, "blob_hash": blob_hash, "deduped": deduped});
    apply_meta(&mut event, meta);
    crate::audit::record(&mut tx, &event).await?;
    tx.commit().await?;
    Ok(CompletedUpload {
        file_id,
        version_id,
        blob_hash: blob_hash.to_string(),
        size_bytes,
        is_new_file,
        deduped,
    })
}

/// Sniff the first [`MEDIA_SNIFF_BYTES`] of a staged file and store
/// the classification (FR-D2, FR-D6). Best-effort by design: every
/// failure path logs a warning and returns, so classification can never
/// fail an upload — the `compress` / `thumbnails` jobs re-classify from
/// the full bytes (see `job_handlers::classify_and_store`).
async fn classify_staged_file(
    db: &Db,
    actor: &Actor,
    file_id: &str,
    name: &str,
    staging_path: &Path,
) {
    use tokio::io::AsyncReadExt;
    let mut file = match tokio::fs::File::open(staging_path).await {
        Ok(file) => file,
        Err(err) => {
            tracing::warn!(error = %err, file_id = %file_id, "classification skipped: staged file unreadable");
            return;
        }
    };
    let mut buffer = vec![0u8; MEDIA_SNIFF_BYTES];
    let read = match file.read(&mut buffer).await {
        Ok(read) => read,
        Err(err) => {
            tracing::warn!(error = %err, file_id = %file_id, "classification skipped: staged file read failed");
            return;
        }
    };
    buffer.truncate(read);
    let detection = super::media::detect(&buffer, name);
    let mut metadata = super::media::extract_metadata(&buffer, &detection);
    if detection.category == super::media::FileCategory::Audio {
        // Item 2.8: audio tags/duration can live at end-of-file
        // (ID3v1, trailing tags), past this 8 KiB sniff — so lofty
        // reads them as empty from the truncated buffer and the
        // stale empties would persist (the compress job skips
        // re-classification once a MIME is set). Re-extract from
        // the full staging file on disk instead: lofty seeks, so
        // this costs no whole-file read. A failed re-extraction
        // keeps the sniff's values (see `merge_full_audio`).
        let full = super::media::extract_audio_metadata_from_path(staging_path);
        metadata.merge_full_audio(full);
    }
    let classification = super::media::to_classification(&detection, &metadata);
    if let Err(err) = apply_classification(db, actor, file_id, &classification).await {
        tracing::warn!(error = %err, file_id = %file_id, "classification failed; background jobs re-classify");
    }
}

/// Stream-hash a staging file with BLAKE3 and SHA-256 in one pass
/// (constant memory, NFR-P2). Returns `(blake3_hex, sha256_hex, bytes)`.
async fn hash_staging_file(path: &Path) -> AppResult<(String, String, u64)> {
    use sha2::Digest;
    use tokio::io::AsyncReadExt;
    let mut file = tokio::fs::File::open(path).await?;
    let mut blake = blake3::Hasher::new();
    let mut sha = sha2::Sha256::new();
    let mut buffer = vec![0u8; crate::config::IO_CHUNK_SIZE_BYTES];
    let mut counted: u64 = 0;
    loop {
        let read = file.read(&mut buffer).await?;
        if read == 0 {
            break;
        }
        blake.update(&buffer[..read]);
        sha.update(&buffer[..read]);
        counted += read as u64;
    }
    let sha_hex: String = sha
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Ok((blake.finalize().to_hex().to_string(), sha_hex, counted))
}

/// Constant-time hex comparison (avoids leaking the expected checksum
/// through timing; the values compared are hashes, never secrets).
fn constant_time_eq_hex(left: &str, right: &str) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut diff: u8 = 0;
    for (a, b) in left.bytes().zip(right.bytes()) {
        diff |= a ^ b;
    }
    diff == 0
}

/// Next version number for a file (`MAX(version) + 1`, or 1).
/// `MAX` over no rows yields one NULL row, so the scalar is decoded as
/// `Option<i64>` (decoding NULL as `i64` would fail at runtime).
async fn next_version_number(pool: &SqlitePool, file_id: &str) -> AppResult<i64> {
    let max: Option<i64> =
        sqlx::query_scalar("SELECT MAX(version) FROM versions WHERE file_id = ?")
            .bind(file_id)
            .fetch_one(pool)
            .await?;
    Ok(max.unwrap_or(0) + 1)
}

/// Same, inside a transaction. The caller retries the whole transaction
/// when the insert loses a version-number race.
async fn next_version_number_in_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    file_id: &str,
) -> AppResult<i64> {
    let max: Option<i64> =
        sqlx::query_scalar("SELECT MAX(version) FROM versions WHERE file_id = ?")
            .bind(file_id)
            .fetch_one(&mut **tx)
            .await?;
    Ok(max.unwrap_or(0) + 1)
}

/// Blob address + size of one version row.
async fn current_version_blob(pool: &SqlitePool, version_id: &str) -> AppResult<(String, i64)> {
    let row: Option<(String, i64)> =
        sqlx::query_as("SELECT blob_hash, size_bytes FROM versions WHERE id = ?")
            .bind(version_id)
            .fetch_optional(pool)
            .await?;
    row.ok_or(AppError::NotFound)
}

/// Decrement refcounts for every version of a file, inside the caller's
/// transaction (called before the file row is deleted; the GC job later
/// removes `ref_count = 0` blobs, FR-V2). The decrement is scoped to
/// the file owner's blob rows: another user's row for the same hash
/// must never lose a reference when this user's file is deleted.
async fn decrement_file_refcounts(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    file_id: &str,
) -> AppResult<()> {
    let owner_id: Option<String> = sqlx::query_scalar("SELECT owner_id FROM files WHERE id = ?")
        .bind(file_id)
        .fetch_optional(&mut **tx)
        .await?;
    let Some(owner_id) = owner_id else {
        return Ok(());
    };
    let blobs: Vec<(String, i64)> = sqlx::query_as(
        "SELECT blob_hash, COUNT(*) FROM versions WHERE file_id = ? GROUP BY blob_hash",
    )
    .bind(file_id)
    .fetch_all(&mut **tx)
    .await?;
    for (hash, count) in blobs {
        sqlx::query("UPDATE blobs SET ref_count = ref_count - ? WHERE hash = ? AND owner_id = ?")
            .bind(count)
            .bind(&hash)
            .bind(&owner_id)
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}

/// Copy request metadata (IP, user agent, correlation id) into an audit
/// event (FR-L3). The correlation id is generated server-side when the
/// caller did not supply one.
fn apply_meta(event: &mut ActivityEvent, meta: &RequestMeta) {
    event.actor_ip = meta.actor_ip.clone();
    event.user_agent = meta.user_agent.clone();
    event.correlation_id = Some(
        meta.correlation_id
            .clone()
            .unwrap_or_else(|| Id::new().to_string()),
    );
    event.outcome = Outcome::Success;
}

/// Whether a string is a plausible BLAKE3 hex digest (64 hex chars).
pub fn is_blake3_hex(value: &str) -> bool {
    value.len() == BLAKE3_HEX_LEN && value.chars().all(|c| c.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::SqlitePool;

    const TEST_USER_ID: &str = "user-test-1";
    const TEST_USER_EMAIL: &str = "test@example.invalid";
    const TEST_USER_2_ID: &str = "user-test-2";
    const TEST_USER_2_EMAIL: &str = "test-2@example.invalid";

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

    async fn seed_user(db: &Db) {
        seed_user_with_id(db, TEST_USER_ID, TEST_USER_EMAIL).await;
    }

    async fn seed_user_with_id(db: &Db, id: &str, email: &str) {
        let now_ms = now_epoch_ms();
        sqlx::query(
            "INSERT INTO users (id, email, password_hash, display_name, created_at, updated_at) \
             VALUES (?, ?, 'x', 'Test', ?, ?)",
        )
        .bind(id)
        .bind(email)
        .bind(now_ms)
        .bind(now_ms)
        .execute(db.pool())
        .await
        .expect("seed user");
    }

    fn actor() -> Actor {
        Actor::new(TEST_USER_ID, false)
    }

    fn actor_for(user_id: &str) -> Actor {
        Actor::new(user_id, false)
    }

    /// Trash a file and permanently delete it, faking the trash age
    /// past the retention window (the permanent-delete gate).
    /// Thumbnails go to a throwaway store (these tests assert the
    /// row/refcount behavior, not the thumbnail cleanup — the
    /// Stream 4 integration tests cover that against a real store).
    async fn trash_and_permanently_delete(db: &Db, actor: &Actor, file_id: &str) {
        trash_file(db, actor, &meta(), file_id)
            .await
            .expect("trash file");
        let old = now_epoch_ms() - TRASH_RETENTION_MS - SECS_PER_DAY as i64 * MILLIS_PER_SECOND;
        sqlx::query("UPDATE files SET deleted_at = ? WHERE id = ?")
            .bind(old)
            .bind(file_id)
            .execute(db.pool())
            .await
            .expect("fake trash age");
        let store =
            ThumbnailStore::new(std::env::temp_dir().join(format!("od-thumbs-test-{}", Id::new())));
        permanently_delete_file(db, actor, &meta(), file_id, &store)
            .await
            .expect("permanent delete");
    }

    fn meta() -> RequestMeta {
        RequestMeta::default()
    }

    async fn write_staging(dir: &std::path::Path, data: &[u8]) -> std::path::PathBuf {
        let path = dir.join(format!("staging-{}.part", Id::new()));
        tokio::fs::write(&path, data).await.expect("write staging");
        path
    }

    /// MP3 fixture: silent MPEG-1 Layer III frames (128 kbps,
    /// 44.1 kHz, 417 bytes each) + a 128-byte ID3v1 tag at
    /// end-of-file. The file is longer than the 8 KiB sniff, so the
    /// tag sits past the finalize sniff window (item 2.8).
    fn mp3_with_id3v1_bytes() -> Vec<u8> {
        /// MPEG-1 Layer III frame length at 128 kbps / 44.1 kHz.
        const FRAME_LEN: usize = 417;
        /// Frame count: 48 frames is ~1.25 s and past 8 KiB total.
        const FRAME_COUNT: usize = 48;
        let mut bytes = Vec::new();
        for _ in 0..FRAME_COUNT {
            bytes.extend_from_slice(&[0xFF, 0xFB, 0x90, 0x00]);
            bytes.extend(std::iter::repeat_n(0u8, FRAME_LEN - 4));
        }
        let mut tag = vec![0u8; 128];
        tag[0..3].copy_from_slice(b"TAG");
        tag[3..3 + 9].copy_from_slice(b"Test Song");
        tag[33..33 + 11].copy_from_slice(b"Test Artist");
        bytes.extend_from_slice(&tag);
        bytes
    }

    #[test]
    fn name_validation_rejects_separators_empty_and_dot_names() {
        assert!(validate_name("report.pdf").is_ok());
        assert!(validate_name("").is_err());
        assert!(validate_name(".").is_err());
        assert!(validate_name("..").is_err());
        assert!(validate_name("a/b").is_err());
        assert!(validate_name("a\\b").is_err());
        assert!(validate_name("a\0b").is_err());
        assert!(validate_name(&"x".repeat(MAX_NAME_CHARS + 1)).is_err());
        assert!(validate_name(&"x".repeat(MAX_NAME_CHARS)).is_ok());
    }

    #[test]
    fn range_parsing_covers_full_open_suffix_and_bad_ranges() {
        assert_eq!(parse_range(None, 100), RangeOutcome::Full);
        assert_eq!(
            parse_range(Some("bytes=0-99"), 100),
            RangeOutcome::Ranged { start: 0, end: 99 }
        );
        assert_eq!(
            parse_range(Some("bytes=10-"), 100),
            RangeOutcome::Ranged { start: 10, end: 99 }
        );
        assert_eq!(
            parse_range(Some("bytes=-10"), 100),
            RangeOutcome::Ranged { start: 90, end: 99 }
        );
        assert_eq!(
            parse_range(Some("bytes=0-1000"), 100),
            RangeOutcome::Ranged { start: 0, end: 99 }
        );
        assert_eq!(
            parse_range(Some("bytes=100-200"), 100),
            RangeOutcome::Unsatisfiable
        );
        assert_eq!(
            parse_range(Some("bytes=50-10"), 100),
            RangeOutcome::Unsatisfiable
        );
        assert_eq!(
            parse_range(Some("bytes=-0"), 100),
            RangeOutcome::Unsatisfiable
        );
        assert_eq!(
            parse_range(Some("bytes=0-0"), 0),
            RangeOutcome::Unsatisfiable
        );
        // Multi-range and garbage are ignored (full response), not 416.
        assert_eq!(
            parse_range(Some("bytes=0-9,20-29"), 100),
            RangeOutcome::Full
        );
        assert_eq!(parse_range(Some("items=0-9"), 100), RangeOutcome::Full);
        assert_eq!(parse_range(Some("bytes=abc"), 100), RangeOutcome::Full);
    }

    #[tokio::test]
    async fn nested_folders_and_duplicate_name_conflict() {
        let db = test_db().await;
        seed_user(&db).await;
        let actor = actor();
        let top = create_folder(&db, &actor, &meta(), None, "Docs")
            .await
            .expect("create folder");
        let child = create_folder(&db, &actor, &meta(), Some(&top.id), "2026")
            .await
            .expect("create nested folder");
        assert_eq!(child.parent_id.as_deref(), Some(top.id.as_str()));
        let clash = create_folder(&db, &actor, &meta(), Some(&top.id), "2026").await;
        assert!(clash.is_err(), "duplicate folder name must conflict");
        assert!(validate_name("bad/name").is_err());
    }

    #[tokio::test]
    async fn finalize_twice_dedups_to_one_blob_with_refcount_two() {
        let db = test_db().await;
        seed_user(&db).await;
        let dir = std::env::temp_dir().join(format!("od-files-test-{}", Id::new()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let blobs = crate::storage::LocalBlobStore::new(dir.join("blobs"));
        let jobs = JobQueue::new(db.clone());
        let data = b"same bytes, uploaded twice";
        let first_path = write_staging(&dir, data).await;
        let first = finalize_upload(
            &db,
            &blobs,
            &jobs,
            &actor(),
            &meta(),
            None,
            "a.txt",
            &first_path,
            data.len() as u64,
            None,
        )
        .await
        .expect("first upload");
        assert!(first.is_new_file);
        assert!(!first.deduped);
        let second_path = write_staging(&dir, data).await;
        let second = finalize_upload(
            &db,
            &blobs,
            &jobs,
            &actor(),
            &meta(),
            None,
            "b.txt",
            &second_path,
            data.len() as u64,
            None,
        )
        .await
        .expect("second upload");
        assert_eq!(first.blob_hash, second.blob_hash);
        assert!(second.deduped);
        let ref_count: i64 = sqlx::query_scalar("SELECT ref_count FROM blobs WHERE hash = ?")
            .bind(&first.blob_hash)
            .fetch_one(db.pool())
            .await
            .expect("refcount");
        assert_eq!(ref_count, 2);
        let blob_rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM blobs")
            .fetch_one(db.pool())
            .await
            .expect("blob count");
        assert_eq!(blob_rows, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Item 2.8 regression: an MP3 whose ID3v1 tag lives at
    /// end-of-file, past the 8 KiB finalize sniff, must still have
    /// its title/artist stored after `finalize_upload` — the sniff
    /// alone would store empty audio metadata and the compress job
    /// would never repair it.
    #[tokio::test]
    async fn finalize_stores_audio_tags_from_end_of_file() {
        let db = test_db().await;
        seed_user(&db).await;
        let dir = std::env::temp_dir().join(format!("od-files-test-{}", Id::new()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let blobs = crate::storage::LocalBlobStore::new(dir.join("blobs"));
        let jobs = JobQueue::new(db.clone());
        let data = mp3_with_id3v1_bytes();
        assert!(data.len() > crate::config::MEDIA_SNIFF_BYTES);
        let path = write_staging(&dir, &data).await;
        let completed = finalize_upload(
            &db,
            &blobs,
            &jobs,
            &actor(),
            &meta(),
            None,
            "song.mp3",
            &path,
            data.len() as u64,
            None,
        )
        .await
        .expect("upload");
        let row: (Option<String>, Option<String>, String, Option<f64>) =
            sqlx::query_as("SELECT title, artist, category, duration_secs FROM files WHERE id = ?")
                .bind(&completed.file_id)
                .fetch_one(db.pool())
                .await
                .expect("file row");
        assert_eq!(row.0.as_deref(), Some("Test Song"));
        assert_eq!(row.1.as_deref(), Some("Test Artist"));
        assert_eq!(row.2, "audio");
        assert!(row.3.is_some(), "duration must be stored");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Per-user dedup (FR-V2, D-10): the same bytes uploaded by two
    /// different users get separate blob rows — no cross-user sharing
    /// and no existence leak — while the same user uploading twice
    /// still dedups within their own rows.
    #[tokio::test]
    async fn same_bytes_by_two_users_get_separate_blobs() {
        let db = test_db().await;
        seed_user(&db).await;
        seed_user_with_id(&db, TEST_USER_2_ID, TEST_USER_2_EMAIL).await;
        let dir = std::env::temp_dir().join(format!("od-files-test-{}", Id::new()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let blobs = crate::storage::LocalBlobStore::new(dir.join("blobs"));
        let jobs = JobQueue::new(db.clone());
        let data = b"same bytes, two owners";
        let upload = async |db: &Db,
                            blobs: &crate::storage::LocalBlobStore,
                            jobs: &JobQueue,
                            actor: &Actor,
                            name: &str| {
            let path = write_staging(&dir, data).await;
            finalize_upload(
                db,
                blobs,
                jobs,
                actor,
                &meta(),
                None,
                name,
                &path,
                data.len() as u64,
                None,
            )
            .await
            .expect("upload")
        };
        let first = upload(&db, &blobs, &jobs, &actor(), "a.txt").await;
        let second = upload(&db, &blobs, &jobs, &actor_for(TEST_USER_2_ID), "b.txt").await;
        let third = upload(&db, &blobs, &jobs, &actor(), "c.txt").await;
        // Same content hash for all three — the bytes are identical.
        assert_eq!(first.blob_hash, second.blob_hash);
        assert_eq!(first.blob_hash, third.blob_hash);
        // But the second user does NOT get a dedup hit: their bytes are
        // new to them. Only the first user's repeat dedups.
        assert!(!first.deduped);
        assert!(!second.deduped, "another user's bytes must not dedup");
        assert!(third.deduped);
        // Two rows (one per owner), not one global row.
        let blob_rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM blobs")
            .fetch_one(db.pool())
            .await
            .expect("blob count");
        assert_eq!(blob_rows, 2);
        let refcounts: Vec<(String, i64)> = sqlx::query_as(
            "SELECT owner_id, ref_count FROM blobs WHERE hash = ? ORDER BY owner_id",
        )
        .bind(&first.blob_hash)
        .fetch_all(db.pool())
        .await
        .expect("refcounts");
        assert_eq!(
            refcounts,
            vec![
                (TEST_USER_ID.to_string(), 2),
                (TEST_USER_2_ID.to_string(), 1),
            ]
        );
        // Both owners can still read the bytes.
        assert!(
            blobs
                .get(&first.blob_hash)
                .await
                .expect("blob read")
                .is_some()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Permanent delete + GC with per-user dedup: deleting one user's
    /// last reference removes only their row — the shared on-disk
    /// object survives while the other user still references it, and
    /// is deleted only once the last owner's row is gone.
    #[tokio::test]
    async fn permanent_delete_by_one_user_keeps_other_users_download() {
        let db = test_db().await;
        seed_user(&db).await;
        seed_user_with_id(&db, TEST_USER_2_ID, TEST_USER_2_EMAIL).await;
        let dir = std::env::temp_dir().join(format!("od-files-test-{}", Id::new()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let blobs = crate::storage::LocalBlobStore::new(dir.join("blobs"));
        let jobs = JobQueue::new(db.clone());
        let data = b"shared bytes, separate owners";
        let first_path = write_staging(&dir, data).await;
        let first = finalize_upload(
            &db,
            &blobs,
            &jobs,
            &actor(),
            &meta(),
            None,
            "a.txt",
            &first_path,
            data.len() as u64,
            None,
        )
        .await
        .expect("first upload");
        let second_path = write_staging(&dir, data).await;
        let second = finalize_upload(
            &db,
            &blobs,
            &jobs,
            &actor_for(TEST_USER_2_ID),
            &meta(),
            None,
            "b.txt",
            &second_path,
            data.len() as u64,
            None,
        )
        .await
        .expect("second upload");
        let hash = first.blob_hash.clone();
        assert_eq!(hash, second.blob_hash);

        trash_and_permanently_delete(&db, &actor(), &first.file_id).await;
        let stats = crate::services::versions::gc_blobs(&db, &blobs)
            .await
            .expect("gc after first delete");
        assert_eq!(stats.blob_rows_deleted, 1);
        assert_eq!(stats.blobs_deleted, 0, "object must survive for user 2");
        let remaining: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM blobs")
            .fetch_one(db.pool())
            .await
            .expect("blob count");
        assert_eq!(remaining, 1);
        let ref_count: i64 =
            sqlx::query_scalar("SELECT ref_count FROM blobs WHERE owner_id = ? AND hash = ?")
                .bind(TEST_USER_2_ID)
                .bind(&hash)
                .fetch_one(db.pool())
                .await
                .expect("user 2 refcount");
        assert_eq!(ref_count, 1);
        assert!(
            blobs.get(&hash).await.expect("blob read").is_some(),
            "user 2 must still download"
        );

        trash_and_permanently_delete(&db, &actor_for(TEST_USER_2_ID), &second.file_id).await;
        let stats = crate::services::versions::gc_blobs(&db, &blobs)
            .await
            .expect("gc after second delete");
        assert_eq!(stats.blob_rows_deleted, 1);
        assert_eq!(
            stats.blobs_deleted, 1,
            "last reference gone: object deleted"
        );
        let remaining: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM blobs")
            .fetch_one(db.pool())
            .await
            .expect("blob count");
        assert_eq!(remaining, 0);
        assert!(
            blobs.get(&hash).await.expect("blob read").is_none(),
            "object must be gone"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn overwrite_creates_a_new_version_and_trash_uses_a_marker() {
        let db = test_db().await;
        seed_user(&db).await;
        let dir = std::env::temp_dir().join(format!("od-files-test-{}", Id::new()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let blobs = crate::storage::LocalBlobStore::new(dir.join("blobs"));
        let jobs = JobQueue::new(db.clone());
        let first_path = write_staging(&dir, b"version one").await;
        let first = finalize_upload(
            &db,
            &blobs,
            &jobs,
            &actor(),
            &meta(),
            None,
            "doc.txt",
            &first_path,
            b"version one".len() as u64,
            None,
        )
        .await
        .expect("v1");
        let second_path = write_staging(&dir, b"version two!").await;
        let second = finalize_upload(
            &db,
            &blobs,
            &jobs,
            &actor(),
            &meta(),
            None,
            "doc.txt",
            &second_path,
            b"version two!".len() as u64,
            None,
        )
        .await
        .expect("v2");
        assert_eq!(first.file_id, second.file_id);
        assert!(!second.is_new_file);
        let file = get_file(&db, &actor(), &first.file_id)
            .await
            .expect("get file");
        assert_eq!(file.current_version, Some(2));
        // The metadata version is independent of the content version:
        // two content versions exist, but the metadata version is still
        // 1 (no rename/move yet). A stale base_version is a 409.
        assert_eq!(file.version, 1);
        let stale = rename_or_move_file(
            &db,
            &actor(),
            &meta(),
            &first.file_id,
            Some("renamed.txt"),
            None,
            0,
        )
        .await;
        assert!(stale.is_err(), "stale base_version must conflict");
        let unchanged = get_file(&db, &actor(), &first.file_id)
            .await
            .expect("get file");
        assert_eq!(unchanged.name, "doc.txt");
        assert_eq!(unchanged.current_version, Some(2));
        // Rename with the right base_version works and bumps the
        // metadata version; the old base_version is now stale.
        let renamed = rename_or_move_file(
            &db,
            &actor(),
            &meta(),
            &first.file_id,
            Some("renamed.txt"),
            None,
            1,
        )
        .await
        .expect("rename with current base_version");
        assert_eq!(renamed.name, "renamed.txt");
        assert_eq!(renamed.version, 2);
        let stale_again = rename_or_move_file(
            &db,
            &actor(),
            &meta(),
            &first.file_id,
            Some("again.txt"),
            None,
            1,
        )
        .await;
        assert!(stale_again.is_err(), "used base_version must conflict");
        // Trash creates a delete-marker version (v3) and flags the file.
        let trashed = trash_file(&db, &actor(), &meta(), &first.file_id)
            .await
            .expect("trash");
        assert!(trashed.is_deleted);
        assert_eq!(trashed.current_version, Some(3));
        let marker: i64 = sqlx::query_scalar("SELECT is_delete_marker FROM versions WHERE id = ?")
            .bind(trashed.current_version_id.as_deref().unwrap_or(""))
            .fetch_one(db.pool())
            .await
            .expect("marker flag");
        assert_eq!(marker, 1);
        // Restore creates a new content version (v4) pointing at v2's blob.
        let restored = restore_file(&db, &actor(), &meta(), &first.file_id)
            .await
            .expect("restore");
        assert!(!restored.is_deleted);
        assert_eq!(restored.current_version, Some(4));
        assert_eq!(restored.size_bytes, Some(b"version two!".len() as i64));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn node_sort_key_parses_known_keys_only() {
        assert_eq!(
            NodeSortKey::parse("created_at").expect("created_at"),
            NodeSortKey::CreatedAt
        );
        assert_eq!(
            NodeSortKey::parse("updated_at").expect("updated_at"),
            NodeSortKey::UpdatedAt
        );
        assert_eq!(NodeSortKey::parse("name").expect("name"), NodeSortKey::Name);
        assert_eq!(NodeSortKey::parse("size").expect("size"), NodeSortKey::Size);
        assert!(NodeSortKey::parse("rank").is_err());
        assert!(NodeSortKey::parse("").is_err());
    }

    #[test]
    fn capabilities_follow_kind_and_trash_state() {
        let live_file = Capabilities::for_file(false);
        assert!(live_file.can_download);
        assert!(live_file.can_favorite);
        assert!(live_file.can_comment);
        assert!(!live_file.can_restore);
        let trashed_file = Capabilities::for_file(true);
        assert!(trashed_file.can_restore);
        assert!(trashed_file.can_delete);
        assert!(!trashed_file.can_download);
        assert!(!trashed_file.can_favorite);
        let live_folder = Capabilities::for_folder(false, false);
        assert!(live_folder.can_download);
        assert!(live_folder.can_move);
        assert!(!live_folder.can_favorite);
        assert!(!live_folder.can_comment);
        let root = Capabilities::for_folder(false, true);
        assert!(root.can_download);
        assert!(root.can_share);
        assert!(!root.can_rename);
        assert!(!root.can_move);
        assert!(!root.can_delete);
        let trashed_folder = Capabilities::for_folder(true, false);
        assert!(trashed_folder.can_restore);
        assert!(!trashed_folder.can_download);
    }
}
