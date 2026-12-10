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
    mp3_with_id3v1_bytes, mp4_bytes, run_job, seed_file, seed_fixture, seed_version, stream4_app,
    thumbnail_via_api, wav_bytes, zip_bytes,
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
