//! Stream 4 integration tests: thumbnails, detection and metadata
//! (doc 02 FR-D2, FR-D4, FR-D6; doc 03 §6 step 3.10).
//!
//! Every test runs the real router over a real SQLite database with
//! the full migration set, and drives the real `thumbnails` job — no
//! HTTP stub, no in-memory fake. Fixture bytes are generated in-test
//! (see `stream4_common.rs`).

mod stream4_common;

use axum::http::StatusCode;
use open_drive_core::services::media::ThumbnailStore;
use stream4_common::{
    exif_jpeg_rich, file_classification, gradient_jpeg, gradient_png, mp3_with_artwork_bytes,
    mp3_with_id3v1_bytes, mp4_bytes, mp4_with_cover_bytes, run_job, seed_file, seed_fixture,
    seed_version, solid_png_rgb, stream4_app, thumbnail_via_api, wav_bytes, webm_with_cover_bytes,
    zip_bytes,
};

const OWNER: (&str, bool) = ("user-owner", false);
const OTHER: (&str, bool) = ("user-other", false);

#[tokio::test]
async fn thumbnail_endpoint_serves_both_sizes_and_enforces_access() {
    let app = stream4_app().await;
    seed_fixture(&app.db).await;
    let png = gradient_png(512, 384);
    let hash = seed_version(&app, "version-1", "file-2", "user-owner", &png).await;
    run_job(&app, "thumbnails", "file-2", "version-1", &hash).await;

    let store = ThumbnailStore::from_blob_root(&app.dir.join("blobs"));

    // Grid size: 200, PNG, bytes equal the stored derived file.
    let (status, headers, bytes) = thumbnail_via_api(&app, "file-2", Some(256), Some(OWNER)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-type"], "image/png");
    let stored_grid = store
        .get("file-2", 256)
        .await
        .expect("read stored thumbnail")
        .expect("grid thumbnail must exist");
    assert_eq!(bytes, stored_grid);
    let grid = image::load_from_memory(&bytes).expect("grid decodes");
    assert_eq!((grid.width(), grid.height()), (256, 192));

    // Lightbox size: the source is smaller than 1280 px, so the
    // thumbnail keeps the source size (never upscaled).
    let (status, _, bytes) = thumbnail_via_api(&app, "file-2", Some(1280), Some(OWNER)).await;
    assert_eq!(status, StatusCode::OK);
    let lightbox = image::load_from_memory(&bytes).expect("lightbox decodes");
    assert_eq!((lightbox.width(), lightbox.height()), (512, 384));

    // No `size` defaults to the grid size.
    let (status, _, default_bytes) = thumbnail_via_api(&app, "file-2", None, Some(OWNER)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(default_bytes, stored_grid);

    // Any other size is a validation error, never a silent resize.
    let (status, _, _) = thumbnail_via_api(&app, "file-2", Some(999), Some(OWNER)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    // Access: another user gets 403, anonymous gets 401, an unknown
    // file is 404.
    let (status, _, _) = thumbnail_via_api(&app, "file-2", Some(256), Some(OTHER)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _, _) = thumbnail_via_api(&app, "file-2", Some(256), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _, _) = thumbnail_via_api(&app, "no-such-file", Some(256), Some(OWNER)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn thumbnail_not_generated_yet_is_404() {
    let app = stream4_app().await;
    seed_fixture(&app.db).await;
    let png = gradient_png(64, 64);
    seed_version(&app, "version-1", "file-2", "user-owner", &png).await;
    // No thumbnails job ran: the grid must not serve a full original
    // or a placeholder — it 404s (FR-D4).
    let (status, _, _) = thumbnail_via_api(&app, "file-2", Some(256), Some(OWNER)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn thumbnails_job_backfills_classification_and_metadata() {
    let app = stream4_app().await;
    seed_fixture(&app.db).await;
    let jpeg = gradient_jpeg(320, 240, 90);
    let hash = seed_version(&app, "version-1", "file-2", "user-owner", &jpeg).await;
    run_job(&app, "thumbnails", "file-2", "version-1", &hash).await;

    // Detection + metadata stored once, never recomputed on list.
    let row = file_classification(&app, "file-2").await;
    assert_eq!(row.detected_mime.as_deref(), Some("image/jpeg"));
    assert_eq!(row.extension_mime.as_deref(), Some("image/jpeg"));
    assert_eq!(row.category, "image");
    assert_eq!(row.mime_mismatch, 0);
    assert_eq!(row.width, Some(320));
    assert_eq!(row.height, Some(240));

    // Both thumbnails exist.
    let (status, _, _) = thumbnail_via_api(&app, "file-2", Some(256), Some(OWNER)).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, _) = thumbnail_via_api(&app, "file-2", Some(1280), Some(OWNER)).await;
    assert_eq!(status, StatusCode::OK);

    // A second run regenerates the same thumbnails (the job deletes
    // first, then generates — item 2.6 — so the outcome is
    // idempotent even though the work is no longer skipped).
    run_job(&app, "thumbnails", "file-2", "version-1", &hash).await;
    let (status, _, _) = thumbnail_via_api(&app, "file-2", Some(256), Some(OWNER)).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn thumbnails_job_flags_mime_mismatch_and_serves_no_thumbnail() {
    let app = stream4_app().await;
    seed_fixture(&app.db).await;
    // A ZIP archive wearing a `.jpg` name (FR-D2, AC9): magic wins
    // over the extension, the mismatch is flagged, and no thumbnail
    // is ever generated or served as an image.
    let zip = zip_bytes();
    let hash = seed_version(&app, "version-1", "file-2", "user-owner", &zip).await;
    run_job(&app, "thumbnails", "file-2", "version-1", &hash).await;

    let row = file_classification(&app, "file-2").await;
    assert_eq!(row.detected_mime.as_deref(), Some("application/zip"));
    assert_eq!(row.extension_mime.as_deref(), Some("image/jpeg"));
    assert_eq!(row.category, "other");
    assert_eq!(row.mime_mismatch, 1);

    let (status, _, _) = thumbnail_via_api(&app, "file-2", Some(256), Some(OWNER)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn audio_metadata_extracted_and_no_thumbnail_generated() {
    let app = stream4_app().await;
    seed_fixture(&app.db).await;
    seed_file(&app.db, "file-3", "folder-1", "user-owner", "song.wav").await;
    let wav = wav_bytes(1);
    let hash = seed_version(&app, "version-1", "file-3", "user-owner", &wav).await;
    run_job(&app, "thumbnails", "file-3", "version-1", &hash).await;

    let row = file_classification(&app, "file-3").await;
    assert_eq!(row.category, "audio");
    assert_eq!(row.mime_mismatch, 0);
    let duration = row.duration_secs.expect("WAV duration must be stored");
    assert!(
        (duration - 1.0).abs() < 0.1,
        "duration {duration} should be ~1s"
    );

    // Audio gets no thumbnail.
    let (status, _, _) = thumbnail_via_api(&app, "file-3", Some(256), Some(OWNER)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn video_metadata_extracted_and_no_thumbnail_generated() {
    let app = stream4_app().await;
    seed_fixture(&app.db).await;
    seed_file(&app.db, "file-4", "folder-1", "user-owner", "clip.mp4").await;
    let mp4 = mp4_bytes();
    let hash = seed_version(&app, "version-1", "file-4", "user-owner", &mp4).await;
    run_job(&app, "thumbnails", "file-4", "version-1", &hash).await;

    // Magic-first: an MP4 is `video`, not audio or other.
    let row = file_classification(&app, "file-4").await;
    assert_eq!(row.detected_mime.as_deref(), Some("video/mp4"));
    assert_eq!(row.extension_mime.as_deref(), Some("video/mp4"));
    assert_eq!(row.category, "video");
    assert_eq!(row.mime_mismatch, 0);
    // Phase 2 item 2.2: the pure-Rust parser reads duration,
    // dimensions and codec from the container itself.
    let duration = row.duration_secs.expect("video duration must be stored");
    assert!(
        (duration - 5.0).abs() < 0.01,
        "duration {duration} should be 5s"
    );
    assert_eq!(row.width, Some(640));
    assert_eq!(row.height, Some(360));
    assert_eq!(row.codec.as_deref(), Some("avc1"));

    // Video gets no thumbnail.
    let (status, _, _) = thumbnail_via_api(&app, "file-4", Some(256), Some(OWNER)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn audio_artwork_generates_thumbnail_and_flag() {
    let app = stream4_app().await;
    seed_fixture(&app.db).await;
    seed_file(&app.db, "file-5", "folder-1", "user-owner", "song.mp3").await;
    let mp3 = mp3_with_artwork_bytes();
    let hash = seed_version(&app, "version-1", "file-5", "user-owner", &mp3).await;
    run_job(&app, "thumbnails", "file-5", "version-1", &hash).await;

    let row = file_classification(&app, "file-5").await;
    assert_eq!(row.category, "audio");
    assert_eq!(row.has_artwork, 1);

    // The cover art is served through the existing thumbnail
    // endpoint (owner only), at both sizes.
    let (status, headers, bytes) = thumbnail_via_api(&app, "file-5", Some(256), Some(OWNER)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-type"], "image/png");
    let decoded = image::load_from_memory(&bytes).expect("artwork thumbnail decodes");
    assert_eq!((decoded.width(), decoded.height()), (32, 24));
    let (status, _, _) = thumbnail_via_api(&app, "file-5", Some(1280), Some(OWNER)).await;
    assert_eq!(status, StatusCode::OK);

    // Another user gets 403 on the artwork thumbnail too.
    let (status, _, _) = thumbnail_via_api(&app, "file-5", Some(256), Some(OTHER)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn image_orientation_camera_and_gps_extracted() {
    let app = stream4_app().await;
    seed_fixture(&app.db).await;
    let jpeg = exif_jpeg_rich();
    let hash = seed_version(&app, "version-1", "file-2", "user-owner", &jpeg).await;
    run_job(&app, "thumbnails", "file-2", "version-1", &hash).await;

    let row = file_classification(&app, "file-2").await;
    assert_eq!(row.category, "image");
    assert_eq!(row.orientation, Some(6));
    assert_eq!(row.camera.as_deref(), Some("Canon EOS 5D Mark IV"));
    assert_eq!(row.has_gps, 1);
    let latitude = row.gps_latitude.expect("latitude must be stored");
    assert!(
        (latitude - 37.775).abs() < 0.000_001,
        "latitude {latitude} should be 37.775"
    );
    let longitude = row.gps_longitude.expect("longitude must be stored");
    assert!(
        (longitude - -122.419_444).abs() < 0.000_001,
        "longitude {longitude} should be -122.419444"
    );
    // The capture date from the same EXIF block still parses.
    assert!(row.date_taken.is_some());
}

#[tokio::test]
async fn audio_tags_from_end_of_file_stored_by_job() {
    let app = stream4_app().await;
    seed_fixture(&app.db).await;
    seed_file(&app.db, "file-6", "folder-1", "user-owner", "song.mp3").await;
    // ID3v1 lives at end-of-file, past the 8 KiB sniff: the job's
    // full-bytes classification must store it (item 2.8).
    let mp3 = mp3_with_id3v1_bytes();
    assert!(mp3.len() > 8192);
    let hash = seed_version(&app, "version-1", "file-6", "user-owner", &mp3).await;
    run_job(&app, "thumbnails", "file-6", "version-1", &hash).await;

    let row = file_classification(&app, "file-6").await;
    assert_eq!(row.category, "audio");
    assert_eq!(row.title.as_deref(), Some("Test Song"));
    assert_eq!(row.artist.as_deref(), Some("Test Artist"));
    let duration = row.duration_secs.expect("MP3 duration must be stored");
    assert!(
        (duration - 1.25).abs() < 0.1,
        "duration {duration} should be ~1.25s"
    );

    // Audio without artwork still gets no thumbnail.
    let (status, _, _) = thumbnail_via_api(&app, "file-6", Some(256), Some(OWNER)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

// --- Phase 2 Batch B (items 2.3, 2.6) ---

#[tokio::test]
async fn video_cover_art_generates_poster_thumbnail() {
    let app = stream4_app().await;
    seed_fixture(&app.db).await;
    seed_file(&app.db, "file-4", "folder-1", "user-owner", "clip.mp4").await;
    let mp4 = mp4_with_cover_bytes();
    let hash = seed_version(&app, "version-1", "file-4", "user-owner", &mp4).await;
    run_job(&app, "thumbnails", "file-4", "version-1", &hash).await;

    // The container still classifies as video, and the embedded
    // cover marks the file as having artwork (item 2.3).
    let row = file_classification(&app, "file-4").await;
    assert_eq!(row.category, "video");
    assert_eq!(row.has_artwork, 1);

    // The cover art is served through the existing thumbnail
    // endpoint (owner only), at both sizes. The cover is 32x24, so
    // the thumbnails keep the source size (never upscaled).
    let (status, headers, bytes) = thumbnail_via_api(&app, "file-4", Some(256), Some(OWNER)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-type"], "image/png");
    let decoded = image::load_from_memory(&bytes).expect("poster decodes");
    assert_eq!((decoded.width(), decoded.height()), (32, 24));
    let (status, _, _) = thumbnail_via_api(&app, "file-4", Some(1280), Some(OWNER)).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn webm_attached_picture_generates_poster_thumbnail() {
    let app = stream4_app().await;
    seed_fixture(&app.db).await;
    seed_file(&app.db, "file-4", "folder-1", "user-owner", "clip.webm").await;
    let webm = webm_with_cover_bytes();
    let hash = seed_version(&app, "version-1", "file-4", "user-owner", &webm).await;
    run_job(&app, "thumbnails", "file-4", "version-1", &hash).await;

    let row = file_classification(&app, "file-4").await;
    assert_eq!(row.category, "video");
    assert_eq!(row.has_artwork, 1);

    let (status, _, bytes) = thumbnail_via_api(&app, "file-4", Some(256), Some(OWNER)).await;
    assert_eq!(status, StatusCode::OK);
    let decoded = image::load_from_memory(&bytes).expect("poster decodes");
    assert_eq!((decoded.width(), decoded.height()), (32, 24));
}

#[tokio::test]
async fn new_version_regenerates_thumbnail_instead_of_serving_stale() {
    let app = stream4_app().await;
    seed_fixture(&app.db).await;
    // v1: solid red PNG.
    let v1 = solid_png_rgb(64, 48, [200, 30, 90]);
    let hash1 = seed_version(&app, "version-1", "file-2", "user-owner", &v1).await;
    run_job(&app, "thumbnails", "file-2", "version-1", &hash1).await;
    let (status, _, thumb_v1) = thumbnail_via_api(&app, "file-2", Some(256), Some(OWNER)).await;
    assert_eq!(status, StatusCode::OK);

    // v2: solid green PNG, different content, same file.
    let v2 = solid_png_rgb(64, 48, [30, 200, 90]);
    let hash2 = seed_version(&app, "version-2", "file-2", "user-owner", &v2).await;
    run_job(&app, "thumbnails", "file-2", "version-2", &hash2).await;
    let (status, _, thumb_v2) = thumbnail_via_api(&app, "file-2", Some(256), Some(OWNER)).await;
    assert_eq!(status, StatusCode::OK);

    // The thumbnail reflects v2, not v1: different bytes, and the
    // top-left pixel is v2's green.
    assert_ne!(thumb_v1, thumb_v2);
    let decoded = image::load_from_memory(&thumb_v2).expect("v2 thumbnail decodes");
    let pixel = *decoded.to_rgb8().get_pixel(0, 0);
    assert_eq!(pixel, image::Rgb([30, 200, 90]));

    // A superseded job (v1 re-run after v2) must not restore the
    // stale poster.
    run_job(&app, "thumbnails", "file-2", "version-1", &hash1).await;
    let (status, _, thumb_after) = thumbnail_via_api(&app, "file-2", Some(256), Some(OWNER)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(thumb_after, thumb_v2);
}

#[tokio::test]
async fn permanent_delete_removes_thumbnails_and_leaves_no_orphans() {
    use open_drive_core::config::{MILLIS_PER_SECOND, SECS_PER_DAY, TRASH_RETENTION_DAYS};
    use open_drive_core::db::now_epoch_ms;
    use open_drive_core::services::files::{permanently_delete_file, trash_file};
    use open_drive_core::services::{Actor, RequestMeta};

    let app = stream4_app().await;
    seed_fixture(&app.db).await;
    let png = gradient_png(64, 64);
    let hash = seed_version(&app, "version-1", "file-2", "user-owner", &png).await;
    run_job(&app, "thumbnails", "file-2", "version-1", &hash).await;
    let (status, _, _) = thumbnail_via_api(&app, "file-2", Some(256), Some(OWNER)).await;
    assert_eq!(status, StatusCode::OK);

    // Trash the file with an aged deletion, then permanently delete
    // it through the service with the app's real thumbnail store
    // (the route layer passes the same store).
    let actor = Actor::new("user-owner", false);
    trash_file(&app.db, &actor, &RequestMeta::default(), "file-2")
        .await
        .expect("trash file");
    let old = now_epoch_ms()
        - (TRASH_RETENTION_DAYS as i64 + 1) * SECS_PER_DAY as i64 * MILLIS_PER_SECOND;
    sqlx::query("UPDATE files SET deleted_at = ? WHERE id = ?")
        .bind(old)
        .bind("file-2")
        .execute(app.db.pool())
        .await
        .expect("fake trash age");
    let store = ThumbnailStore::from_blob_root(&app.dir.join("blobs"));
    permanently_delete_file(&app.db, &actor, &RequestMeta::default(), "file-2", &store)
        .await
        .expect("permanent delete");

    // The thumbnail endpoint 404s (the file is gone) and no orphan
    // directory remains on disk.
    let (status, _, _) = thumbnail_via_api(&app, "file-2", Some(256), Some(OWNER)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(
        store
            .get("file-2", 256)
            .await
            .expect("read store")
            .is_none()
    );
    assert!(
        store
            .get("file-2", 1280)
            .await
            .expect("read store")
            .is_none()
    );
    assert!(!app.dir.join("blobs/thumbnails/file-2").exists());
}

#[tokio::test]
async fn prune_thumbnails_sweep_removes_orphans_and_keeps_live_thumbnails() {
    use open_drive_core::services::job_handlers::prune_orphan_thumbnails;

    let app = stream4_app().await;
    seed_fixture(&app.db).await;
    // A live file with thumbnails.
    let png = gradient_png(64, 64);
    let hash = seed_version(&app, "version-1", "file-2", "user-owner", &png).await;
    run_job(&app, "thumbnails", "file-2", "version-1", &hash).await;
    // An orphan: thumbnail files for an id with no `files` row (a
    // permanent delete that predated the delete-time cleanup).
    let store = ThumbnailStore::from_blob_root(&app.dir.join("blobs"));
    store
        .put("file-gone", 256, &png)
        .await
        .expect("seed orphan");
    store
        .put("file-gone", 1280, &png)
        .await
        .expect("seed orphan");

    let stats = prune_orphan_thumbnails(&app.db, &store)
        .await
        .expect("sweep");
    assert_eq!(stats.dirs_scanned, 2);
    assert_eq!(stats.orphans_removed, 1);
    // The orphan is gone; the live file's thumbnails survive.
    assert!(store.get("file-gone", 256).await.expect("read").is_none());
    let (status, _, _) = thumbnail_via_api(&app, "file-2", Some(256), Some(OWNER)).await;
    assert_eq!(status, StatusCode::OK);
    // Idempotent: a second sweep removes nothing.
    let stats = prune_orphan_thumbnails(&app.db, &store)
        .await
        .expect("sweep");
    assert_eq!(stats.dirs_scanned, 1);
    assert_eq!(stats.orphans_removed, 0);
}
