//! Dashboard statistics (review-fix round, item 10).
//!
//! Every value is a live aggregate over the caller's own rows —
//! never fabricated. Empty states return zeros and empty arrays.
//! Days are UTC calendar days (`YYYY-MM-DD`, the same rule as the
//! activity log's `day_string`).
//!
//! Category mapping follows the app's own definitions:
//! * `music` is the stored `audio` category;
//! * `documents` is the stored `other` category — the Documents view
//!   is a client-side filter over non-media files (FL-43), i.e.
//!   exactly `category = 'other'` — so the `other` bucket is 0 today
//!   and reserved for future categories;
//! * `folders` counts user-created folders (the implicit root folder
//!   is excluded).

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::config::{Config, DASHBOARD_ACTIVITY_DAYS, DASHBOARD_RECENT_UPLOADS_MAX};
use crate::db::{Db, now_epoch_ms};
use crate::error::AppResult;

use super::Actor;
use super::activity::day_string;
use super::files::{FileDto, get_file};
use super::versions::effective_quota_bytes;

/// Dashboard statistics, as `GET /api/v1/dashboard/stats` returns them.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DashboardStats {
    pub storage: DashboardStorage,
    pub counts: DashboardCounts,
    pub activity_7d: Vec<DayActivity>,
    pub recent_uploads: Vec<FileDto>,
}

/// Storage usage for the dashboard.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DashboardStorage {
    /// Current-version bytes (the quota rule: only current versions
    /// count).
    pub used_bytes: i64,
    /// The effective cap (stored per-user override, or the deployment
    /// default). Always present in this deployment — the cap is never
    /// unlimited — but nullable in the shape for forward compatibility.
    pub total_bytes: Option<i64>,
    pub by_category: DashboardByCategory,
}

/// Current-version bytes by dashboard bucket.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DashboardByCategory {
    pub images: i64,
    pub videos: i64,
    pub music: i64,
    pub documents: i64,
    pub other: i64,
}

/// Live node counts for the dashboard.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DashboardCounts {
    pub files: i64,
    pub folders: i64,
    pub images: i64,
    pub videos: i64,
    pub music: i64,
    pub documents: i64,
}

/// One day of upload/download activity.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DayActivity {
    /// UTC calendar day (`YYYY-MM-DD`).
    pub day: String,
    pub uploads: i64,
    pub downloads: i64,
}

/// Milliseconds in one UTC day (unit conversion, not a business value).
const MILLIS_PER_DAY: i64 = 86_400_000;

/// Compute the dashboard statistics for `user_id`. All four sections
/// are read in one call so the Dashboard page needs no N+1 list
/// fetches.
pub async fn dashboard_stats(db: &Db, config: &Config, user_id: &str) -> AppResult<DashboardStats> {
    // Storage: current versions only, grouped by stored category
    // (the `storage_usage` rule).
    let rows: Vec<(String, i64)> = sqlx::query_as(
        "SELECT f.category, COALESCE(SUM(v.size_bytes), 0) FROM files f \
         JOIN versions v ON v.id = f.current_version_id \
         WHERE f.owner_id = ? AND f.is_deleted = 0 GROUP BY f.category",
    )
    .bind(user_id)
    .fetch_all(db.pool())
    .await?;
    let mut by_category = DashboardByCategory::default();
    for (category, bytes) in rows {
        match category.as_str() {
            "image" => by_category.images += bytes,
            "video" => by_category.videos += bytes,
            "audio" => by_category.music += bytes,
            "other" => by_category.documents += bytes,
            _ => by_category.other += bytes,
        }
    }
    let used_bytes = by_category.images
        + by_category.videos
        + by_category.music
        + by_category.documents
        + by_category.other;
    let total_bytes = effective_quota_bytes(db, user_id, config.default_quota_bytes).await?;
    let total_bytes = i64::try_from(total_bytes).ok();

    // Counts: live files/folders, files by stored category.
    let counts_row: (i64, i64, i64, i64, i64) = sqlx::query_as(
        "SELECT \
         (SELECT COUNT(*) FROM files WHERE owner_id = ? AND is_deleted = 0), \
         (SELECT COUNT(*) FROM folders WHERE owner_id = ? AND is_deleted = 0 AND parent_id IS NOT NULL), \
         (SELECT COUNT(*) FROM files WHERE owner_id = ? AND is_deleted = 0 AND category = 'image'), \
         (SELECT COUNT(*) FROM files WHERE owner_id = ? AND is_deleted = 0 AND category = 'video'), \
         (SELECT COUNT(*) FROM files WHERE owner_id = ? AND is_deleted = 0 AND category = 'audio')",
    )
    .bind(user_id)
    .bind(user_id)
    .bind(user_id)
    .bind(user_id)
    .bind(user_id)
    .fetch_one(db.pool())
    .await?;
    let (files, folders, images, videos, music) = counts_row;
    let documents: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM files WHERE owner_id = ? AND is_deleted = 0 AND category = 'other'",
    )
    .bind(user_id)
    .fetch_one(db.pool())
    .await?;

    // Activity: uploads/downloads per UTC day for the last
    // `DASHBOARD_ACTIVITY_DAYS` days (today included). Only the
    // caller's own events (`actor_id`), never shared files' events.
    let now_ms = now_epoch_ms();
    let window_start_ms = now_ms - DASHBOARD_ACTIVITY_DAYS * MILLIS_PER_DAY;
    let event_rows: Vec<(i64, String, i64)> = sqlx::query_as(
        "SELECT occurred_at / ? AS day_epoch, event_type, COUNT(*) FROM activity_events \
         WHERE actor_id = ? AND event_type IN ('file.uploaded', 'file.downloaded') \
         AND occurred_at >= ? GROUP BY day_epoch, event_type",
    )
    .bind(MILLIS_PER_DAY)
    .bind(user_id)
    .bind(window_start_ms)
    .fetch_all(db.pool())
    .await?;
    let mut per_day: HashMap<i64, (i64, i64)> = HashMap::new();
    for (day_epoch, event_type, count) in event_rows {
        let entry = per_day.entry(day_epoch).or_default();
        match event_type.as_str() {
            "file.uploaded" => entry.0 += count,
            "file.downloaded" => entry.1 += count,
            _ => {}
        }
    }
    let today_epoch = now_ms.div_euclid(MILLIS_PER_DAY);
    let mut activity_7d = Vec::with_capacity(usize::try_from(DASHBOARD_ACTIVITY_DAYS).unwrap_or(0));
    for offset in (0..DASHBOARD_ACTIVITY_DAYS).rev() {
        let day_epoch = today_epoch - offset;
        let (uploads, downloads) = per_day.get(&day_epoch).copied().unwrap_or_default();
        activity_7d.push(DayActivity {
            day: day_string(day_epoch * MILLIS_PER_DAY),
            uploads,
            downloads,
        });
    }

    // Recent uploads: the newest live files, most recent first.
    let actor = Actor::new(user_id, false);
    let recent_ids: Vec<String> = sqlx::query_scalar(
        "SELECT id FROM files WHERE owner_id = ? AND is_deleted = 0 \
         ORDER BY created_at DESC, id DESC LIMIT ?",
    )
    .bind(user_id)
    .bind(i64::try_from(DASHBOARD_RECENT_UPLOADS_MAX).unwrap_or(0))
    .fetch_all(db.pool())
    .await?;
    let mut recent_uploads = Vec::with_capacity(recent_ids.len());
    for file_id in recent_ids {
        if let Ok(file) = get_file(db, &actor, &file_id).await {
            recent_uploads.push(file);
        }
    }

    Ok(DashboardStats {
        storage: DashboardStorage {
            used_bytes,
            total_bytes,
            by_category,
        },
        counts: DashboardCounts {
            files,
            folders,
            images,
            videos,
            music,
            documents,
        },
        activity_7d,
        recent_uploads,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::SqlitePool;

    const TEST_USER_ID: &str = "user-test-1";
    const TEST_USER_EMAIL: &str = "test@example.invalid";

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
    }

    fn test_config() -> Config {
        let mut vars = std::collections::HashMap::new();
        vars.insert(
            "OPEN_DRIVE_SECRET_KEY".to_string(),
            "test-only-secret-key".to_string(),
        );
        Config::from_map(&vars).expect("test config")
    }

    #[tokio::test]
    async fn empty_dashboard_returns_zeros_and_empty_arrays() {
        let db = test_db().await;
        seed_user(&db).await;
        let stats = dashboard_stats(&db, &test_config(), TEST_USER_ID)
            .await
            .expect("stats");
        assert_eq!(stats.storage.used_bytes, 0);
        assert!(stats.storage.total_bytes.is_some());
        assert_eq!(stats.counts.files, 0);
        assert_eq!(stats.counts.folders, 0);
        assert_eq!(stats.activity_7d.len(), 7);
        assert!(
            stats
                .activity_7d
                .iter()
                .all(|day| day.uploads == 0 && day.downloads == 0)
        );
        assert!(stats.recent_uploads.is_empty());
        // Days are consecutive UTC days ending today.
        let today = day_string(now_epoch_ms());
        assert_eq!(stats.activity_7d[6].day, today);
    }
}
