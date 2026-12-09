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
    file_classification, gradient_jpeg, gradient_png, mp4_bytes, run_job, seed_file, seed_fixture,
    seed_version, stream4_app, thumbnail_via_api, wav_bytes, zip_bytes,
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

    // A second run is a no-op (both sizes already exist).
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
async fn video_classifies_as_video_with_no_duration_or_thumbnail() {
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
    // No video-metadata crate is in the tree, so duration and
    // dimensions stay NULL (the frontend `<video>` element reads the
    // duration itself); a NULL here must not become a zero.
    assert_eq!(row.duration_secs, None);
    assert_eq!(row.width, None);
    assert_eq!(row.height, None);

    // Video gets no thumbnail.
    let (status, _, _) = thumbnail_via_api(&app, "file-4", Some(256), Some(OWNER)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}
