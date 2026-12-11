//! Content classification (review-fix round, items 2/5/7e).
//!
//! Two levels:
//! * the editable label lists (`media_classification_lists`, one row
//!   per media type, deployment-wide — a shared file carries one
//!   classification, so the lists must mean the same thing to every
//!   viewer of that file; per-user lists would let two viewers of one
//!   shared file see different labels for it);
//! * one label per file (`file_classifications`).
//!
//! Lists are data (migration 0031 seeds the reference defaults),
//! never code: the Rust side never hardcodes the full lists, only
//! the single default labels ([`DEFAULT_IMAGE_CLASSIFICATION`] /
//! [`DEFAULT_VIDEO_CLASSIFICATION`], config.rs).
//!
//! Rename/delete semantics for `PUT /classifications` — the frozen
//! shape carries plain lists, no rename map, so intent is derived
//! from the diff (see [`list_update_actions`]): the old and new
//! lists are aligned by a minimal edit script (match / insert /
//! delete / substitute). A substitution is a rename of that label
//! and its files are re-pointed; a deletion moves its files to the
//! new list's default label; an insertion or a pure reorder moves no
//! file row. The default label is `Others` / `Other` when present in
//! the new list, else the new list's first label.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::config::{
    CLASSIFICATION_LABEL_MAX_CHARS, CLASSIFICATION_LIST_MAX_LABELS, CLASSIFICATION_LIST_MIN_LABELS,
    DEFAULT_IMAGE_CLASSIFICATION, DEFAULT_VIDEO_CLASSIFICATION,
};
use crate::db::Db;
use crate::error::{AppError, AppResult};

use super::Actor;
use super::files::{Category, FileDto, get_file_readable};
use super::grants::require_edit;

/// Media types with an editable classification list. The stored
/// string is the contract with `media_classification_lists.media`
/// and `file_classifications.media`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClassifiedMedia {
    Images,
    Videos,
}

impl ClassifiedMedia {
    /// The stored string form.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Images => "images",
            Self::Videos => "videos",
        }
    }

    /// Parse a request string. Unknown values are a validation error
    /// (never silently treated as one of the two media types).
    pub fn parse(value: &str) -> AppResult<Self> {
        match value {
            "images" => Ok(Self::Images),
            "videos" => Ok(Self::Videos),
            _ => Err(AppError::validation_failed("classification.unknown_media")),
        }
    }

    /// The default label for this media type: the label a new file
    /// gets at upload finalization.
    pub fn default_label(&self) -> &'static str {
        match self {
            Self::Images => DEFAULT_IMAGE_CLASSIFICATION,
            Self::Videos => DEFAULT_VIDEO_CLASSIFICATION,
        }
    }

    /// The media type for a stored file category, if the category
    /// has a classification list (images and videos only).
    pub fn for_category(category: Category) -> Option<Self> {
        match category {
            Category::Image => Some(Self::Images),
            Category::Video => Some(Self::Videos),
            _ => None,
        }
    }
}

/// The two editable lists, as `GET /classifications` returns them.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ClassificationLists {
    pub images: Vec<String>,
    pub videos: Vec<String>,
}

/// Read the editable lists. A missing row (a database that predates
/// migration 0031, or a deleted row) degrades to the single default
/// label rather than failing the endpoint — the lists are still
/// editable through `PUT`, which re-creates the row.
pub async fn get_classification_lists(db: &Db) -> AppResult<ClassificationLists> {
    let rows: Vec<(String, String)> =
        sqlx::query_as("SELECT media, labels_json FROM media_classification_lists")
            .fetch_all(db.pool())
            .await?;
    let mut lists = ClassificationLists {
        images: vec![DEFAULT_IMAGE_CLASSIFICATION.to_string()],
        videos: vec![DEFAULT_VIDEO_CLASSIFICATION.to_string()],
    };
    for (media, labels_json) in rows {
        let labels: Vec<String> = serde_json::from_str(&labels_json).unwrap_or_default();
        match media.as_str() {
            "images" => lists.images = labels,
            "videos" => lists.videos = labels,
            _ => {}
        }
    }
    Ok(lists)
}

/// Validate one label list: 1–20 labels, each 1–40 characters and
/// non-blank, unique within the list.
fn validate_list(labels: &[String]) -> AppResult<()> {
    let invalid = || AppError::validation_failed("classification.invalid_list");
    if labels.len() < CLASSIFICATION_LIST_MIN_LABELS
        || labels.len() > CLASSIFICATION_LIST_MAX_LABELS
    {
        return Err(invalid());
    }
    let mut seen = HashSet::new();
    for label in labels {
        let chars = label.chars().count();
        if chars == 0 || chars > CLASSIFICATION_LABEL_MAX_CHARS || label.trim().is_empty() {
            return Err(invalid());
        }
        if !seen.insert(label) {
            return Err(invalid());
        }
    }
    Ok(())
}

/// The default label for a new list: the media default (`Others` /
/// `Other`) when the list still contains it, else the list's first
/// label. The list is non-empty by validation.
fn default_for_list(media: ClassifiedMedia, new: &[String]) -> &str {
    if new.iter().any(|label| label == media.default_label()) {
        media.default_label()
    } else {
        &new[0]
    }
}

/// Derive renames and deletions from an old list to a new one (see
/// the module docs). Returns `(renames, dropped)`: `renames` are
/// `(old_label, new_label)` pairs whose files are re-pointed;
/// `dropped` are labels whose files move to the new default.
///
/// Alignment is a minimal edit script over the two lists (labels
/// are unique within a list, so equality is the match): equal labels
/// match; a new label that is an old label coming later means the
/// old label at this position was deleted; an old label that is a
/// new label coming later means the new label was inserted; anything
/// else at the same position is a substitution (a rename). A pure
/// reorder (same label set) is detected up front and moves nothing.
fn list_update_actions(old: &[String], new: &[String]) -> (Vec<(String, String)>, Vec<String>) {
    let old_set: HashSet<&str> = old.iter().map(String::as_str).collect();
    let new_set: HashSet<&str> = new.iter().map(String::as_str).collect();
    if old_set == new_set {
        // A pure reorder (or no change): no file row moves.
        return (Vec::new(), Vec::new());
    }
    let mut renames: Vec<(String, String)> = Vec::new();
    let mut dropped: Vec<String> = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < old.len() && j < new.len() {
        if old[i] == new[j] {
            i += 1;
            j += 1;
        } else if old[i..].contains(&new[j]) {
            // The new label is an old label coming later: the old
            // label at this position was deleted.
            dropped.push(old[i].clone());
            i += 1;
        } else if new[j..].contains(&old[i]) {
            // The old label comes later in the new list: the new
            // label at this position was inserted; no file action.
            j += 1;
        } else {
            // Neither side reappears later: a substitution, i.e. a
            // rename of the old label to the new one.
            renames.push((old[i].clone(), new[j].clone()));
            i += 1;
            j += 1;
        }
    }
    // Any leftover old labels were deleted.
    dropped.extend(old[i..].iter().cloned());
    (renames, dropped)
}

/// Replace both editable lists (PUT). Validates, re-points renamed
/// labels, moves deleted labels' files to the new default, and stores
/// the lists — one transaction, so a failed validation or a failed
/// re-point leaves the old lists and the old file rows untouched.
pub async fn update_classification_lists(
    db: &Db,
    lists: &ClassificationLists,
) -> AppResult<ClassificationLists> {
    validate_list(&lists.images)?;
    validate_list(&lists.videos)?;
    let current = get_classification_lists(db).await?;
    let (image_renames, image_dropped) = list_update_actions(&current.images, &lists.images);
    let (video_renames, video_dropped) = list_update_actions(&current.videos, &lists.videos);
    let image_default = default_for_list(ClassifiedMedia::Images, &lists.images);
    let video_default = default_for_list(ClassifiedMedia::Videos, &lists.videos);
    let mut tx = db.pool().begin().await?;
    for (old_label, new_label) in &image_renames {
        repoint_label(&mut tx, ClassifiedMedia::Images, old_label, new_label).await?;
    }
    for label in &image_dropped {
        repoint_label(&mut tx, ClassifiedMedia::Images, label, image_default).await?;
    }
    for (old_label, new_label) in &video_renames {
        repoint_label(&mut tx, ClassifiedMedia::Videos, old_label, new_label).await?;
    }
    for label in &video_dropped {
        repoint_label(&mut tx, ClassifiedMedia::Videos, label, video_default).await?;
    }
    for (media, labels) in [
        (ClassifiedMedia::Images, &lists.images),
        (ClassifiedMedia::Videos, &lists.videos),
    ] {
        let labels_json = serde_json::to_string(labels)?;
        sqlx::query(
            "INSERT INTO media_classification_lists (media, labels_json) VALUES (?, ?) \
             ON CONFLICT(media) DO UPDATE SET labels_json = excluded.labels_json",
        )
        .bind(media.as_str())
        .bind(&labels_json)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(lists.clone())
}

/// Move every file carrying `old_label` (for `media`) to `new_label`.
async fn repoint_label(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    media: ClassifiedMedia,
    old_label: &str,
    new_label: &str,
) -> AppResult<()> {
    sqlx::query(
        "UPDATE file_classifications SET classification = ? \
         WHERE media = ? AND classification = ?",
    )
    .bind(new_label)
    .bind(media.as_str())
    .bind(old_label)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Set one file's classification label (PATCH). The label must be in
/// the current list for the media (422 otherwise), and the file's
/// stored category must match the media (an image file takes an
/// images label, a video file a videos label; audio / other files
/// have no list). The caller needs edit rights on the file (owner,
/// admin, or an editor grant). Returns the updated node.
pub async fn set_file_classification(
    db: &Db,
    actor: &Actor,
    file_id: &str,
    media: &str,
    label: &str,
) -> AppResult<FileDto> {
    let media = ClassifiedMedia::parse(media)?;
    let lists = get_classification_lists(db).await?;
    let allowed = match media {
        ClassifiedMedia::Images => &lists.images,
        ClassifiedMedia::Videos => &lists.videos,
    };
    if !allowed.iter().any(|entry| entry == label) {
        return Err(AppError::validation_failed("classification.unknown_label"));
    }
    let file = get_file_readable(db, actor, file_id).await?;
    let category = Category::from_db_value(&file.category)?;
    if ClassifiedMedia::for_category(category) != Some(media) {
        return Err(AppError::validation_failed("classification.media_mismatch"));
    }
    require_edit(db, actor, "file", file_id, &file.owner_id).await?;
    sqlx::query(
        "INSERT INTO file_classifications (file_id, media, classification) VALUES (?, ?, ?) \
         ON CONFLICT(file_id) DO UPDATE SET media = excluded.media, \
         classification = excluded.classification",
    )
    .bind(file_id)
    .bind(media.as_str())
    .bind(label)
    .execute(db.pool())
    .await?;
    get_file_readable(db, actor, file_id).await
}

/// Ensure a file's default classification row after (re-)classification
/// (called by `files::apply_classification`, the single writer of the
/// classification columns). An image/video file with no row gets its
/// media's current default label; a row whose media no longer matches
/// the file's category (a re-classification changed the category) is
/// re-pointed to the new media's default; an audio/other file keeps no
/// row (any stale row is removed).
pub async fn ensure_default_classification(
    db: &Db,
    file_id: &str,
    category: Category,
) -> AppResult<()> {
    match ClassifiedMedia::for_category(category) {
        Some(media) => {
            let lists = get_classification_lists(db).await?;
            let labels = match media {
                ClassifiedMedia::Images => &lists.images,
                ClassifiedMedia::Videos => &lists.videos,
            };
            let default = default_for_list(media, labels);
            sqlx::query(
                "INSERT INTO file_classifications (file_id, media, classification) \
                 VALUES (?, ?, ?) \
                 ON CONFLICT(file_id) DO UPDATE SET media = excluded.media, \
                 classification = excluded.classification \
                 WHERE file_classifications.media <> excluded.media",
            )
            .bind(file_id)
            .bind(media.as_str())
            .bind(default)
            .execute(db.pool())
            .await?;
        }
        None => {
            sqlx::query("DELETE FROM file_classifications WHERE file_id = ?")
                .bind(file_id)
                .execute(db.pool())
                .await?;
        }
    }
    Ok(())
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

    async fn seed_user_and_folder(db: &Db) {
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
    }

    /// Insert one file row directly (no upload): `category` is the
    /// stored category, `classification` an optional pre-existing
    /// label row.
    async fn seed_file(
        db: &Db,
        file_id: &str,
        name: &str,
        category: &str,
        classification: Option<(&str, &str)>,
    ) {
        let now_ms = now_epoch_ms();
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
        if let Some((media, label)) = classification {
            sqlx::query(
                "INSERT INTO file_classifications (file_id, media, classification) \
                 VALUES (?, ?, ?)",
            )
            .bind(file_id)
            .bind(media)
            .bind(label)
            .execute(db.pool())
            .await
            .expect("seed classification");
        }
    }

    async fn classification_of(db: &Db, file_id: &str) -> Option<String> {
        sqlx::query_scalar("SELECT classification FROM file_classifications WHERE file_id = ?")
            .bind(file_id)
            .fetch_optional(db.pool())
            .await
            .expect("classification lookup")
    }

    fn actor() -> Actor {
        Actor::new(TEST_USER_ID, false)
    }

    #[tokio::test]
    async fn seeded_lists_are_the_reference_defaults() {
        let db = test_db().await;
        let lists = get_classification_lists(&db).await.expect("lists");
        assert_eq!(
            lists.images,
            vec!["Photos", "Screenshots", "Wallpapers", "Designs", "Others"]
        );
        assert_eq!(lists.videos, vec!["Movies", "Clips", "Recordings", "Other"]);
    }

    #[tokio::test]
    async fn list_validation_rejects_bad_lists() {
        let db = test_db().await;
        let base = get_classification_lists(&db).await.expect("lists");
        // Empty list.
        let mut bad = base.clone();
        bad.images = Vec::new();
        assert!(update_classification_lists(&db, &bad).await.is_err());
        // Too many labels.
        let mut bad = base.clone();
        bad.images = (0..21).map(|i| format!("Label{i}")).collect();
        assert!(update_classification_lists(&db, &bad).await.is_err());
        // Blank label and over-long label.
        let mut bad = base.clone();
        bad.images[0] = "   ".to_string();
        assert!(update_classification_lists(&db, &bad).await.is_err());
        let mut bad = base.clone();
        bad.images[0] = "x".repeat(41);
        assert!(update_classification_lists(&db, &bad).await.is_err());
        // Duplicate labels.
        let mut bad = base.clone();
        bad.images[1] = bad.images[0].clone();
        assert!(update_classification_lists(&db, &bad).await.is_err());
        // A valid update still works afterwards (nothing was half-saved).
        let saved = update_classification_lists(&db, &base).await.expect("save");
        assert_eq!(saved, base);
    }

    #[tokio::test]
    async fn rename_repoints_files_and_delete_moves_to_default() {
        let db = test_db().await;
        seed_user_and_folder(&db).await;
        // Two images: one carries the label being renamed, one the
        // label being deleted.
        seed_file(&db, "file-1", "a.jpg", "image", Some(("images", "Photos"))).await;
        seed_file(&db, "file-2", "b.jpg", "image", Some(("images", "Designs"))).await;
        let mut lists = get_classification_lists(&db).await.expect("lists");
        // Rename Photos -> Pictures (same position), delete Designs.
        lists.images = vec![
            "Pictures".to_string(),
            "Screenshots".to_string(),
            "Wallpapers".to_string(),
            "Others".to_string(),
        ];
        let saved = update_classification_lists(&db, &lists)
            .await
            .expect("update");
        assert_eq!(saved.images[0], "Pictures");
        assert_eq!(
            classification_of(&db, "file-1").await.as_deref(),
            Some("Pictures"),
            "a renamed label re-points its files"
        );
        assert_eq!(
            classification_of(&db, "file-2").await.as_deref(),
            Some("Others"),
            "a deleted label moves its files to the default"
        );
        // A pure reorder moves nothing.
        let mut reordered = saved.clone();
        reordered.images.reverse();
        update_classification_lists(&db, &reordered)
            .await
            .expect("reorder");
        assert_eq!(
            classification_of(&db, "file-1").await.as_deref(),
            Some("Pictures")
        );
    }

    #[tokio::test]
    async fn set_file_classification_validates_label_and_media() {
        let db = test_db().await;
        seed_user_and_folder(&db).await;
        seed_file(&db, "img-1", "a.jpg", "image", None).await;
        seed_file(&db, "vid-1", "b.mp4", "video", None).await;
        seed_file(&db, "aud-1", "c.mp3", "audio", None).await;
        // Unknown label.
        let err = set_file_classification(&db, &actor(), "img-1", "images", "Nope")
            .await
            .expect_err("unknown label must fail");
        assert_eq!(err.message_key(), "classification.unknown_label");
        // Images label on a video file.
        let err = set_file_classification(&db, &actor(), "vid-1", "images", "Photos")
            .await
            .expect_err("media mismatch must fail");
        assert_eq!(err.message_key(), "classification.media_mismatch");
        // Audio files have no list at all.
        assert!(
            set_file_classification(&db, &actor(), "aud-1", "videos", "Movies")
                .await
                .is_err()
        );
        // A valid set stores the label and returns the node.
        let dto = set_file_classification(&db, &actor(), "img-1", "images", "Wallpapers")
            .await
            .expect("set must work");
        assert_eq!(dto.classification.as_deref(), Some("Wallpapers"));
        assert_eq!(
            classification_of(&db, "img-1").await.as_deref(),
            Some("Wallpapers")
        );
        // Missing file.
        assert!(
            set_file_classification(&db, &actor(), "missing", "images", "Photos")
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn ensure_default_assigns_and_clears_by_category() {
        let db = test_db().await;
        seed_user_and_folder(&db).await;
        seed_file(&db, "img-1", "a.jpg", "image", None).await;
        seed_file(&db, "aud-1", "c.mp3", "audio", Some(("images", "Photos"))).await;
        ensure_default_classification(&db, "img-1", Category::Image)
            .await
            .expect("ensure");
        assert_eq!(
            classification_of(&db, "img-1").await.as_deref(),
            Some("Others")
        );
        // An audio file keeps no classification row, even a stale one.
        ensure_default_classification(&db, "aud-1", Category::Audio)
            .await
            .expect("ensure");
        assert_eq!(classification_of(&db, "aud-1").await, None);
    }
}
