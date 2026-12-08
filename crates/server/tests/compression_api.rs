//! Stream 4 integration tests: compression reports + the `compress`
//! job (doc 02 FR-C1–C15, FR-C9; doc 03 §6 step 3.6).
//!
//! Every test runs the real router over a real SQLite database with
//! the full migration set, and drives the real job dispatcher — no
//! HTTP stub, no in-memory fake. Fixture images are generated in-test
//! (see `stream4_common.rs`).

mod stream4_common;

use axum::http::StatusCode;
use futures::StreamExt;
use open_drive_core::db::now_epoch_ms;
use open_drive_core::services::compression::{
    compress_bytes, decompress_generic, encode_webp_lossy, resolve_preset,
};
use open_drive_core::storage::BlobStore;
use stream4_common::{
    exif_jpeg, gradient_jpeg, gradient_png, report_via_api, run_job, seed_fixture, seed_version,
    solid_png, stream4_app,
};

const OWNER: (&str, bool) = ("user-owner", false);
const OTHER: (&str, bool) = ("user-other", false);

/// Read the compressed blob a report points at, via the blob store.
async fn read_compressed_blob(app: &stream4_common::Stream4App, hash: &str) -> Vec<u8> {
    let mut stream = app
        .blobs
        .get(hash)
        .await
        .expect("blob read")
        .expect("compressed blob must exist");
    let mut bytes = Vec::new();
    while let Some(chunk) = stream.next().await {
        bytes.extend_from_slice(&chunk.expect("blob chunk"));
    }
    bytes
}

#[tokio::test]
async fn report_endpoint_returns_seeded_report_and_enforces_access() {
    let app = stream4_app().await;
    seed_fixture(&app.db).await;
    let jpeg = gradient_jpeg(64, 48, 95);
    let hash = seed_version(&app, "version-1", "file-1", "user-owner", &jpeg).await;
    let now_ms = now_epoch_ms();
    sqlx::query(
        "INSERT INTO compression_reports (file_id, version_id, preset, quality, png_level, \
         original_size_bytes, compressed_size_bytes, compressed_blob_hash, mode, \
         metadata_stripped, icc_preserved, summary_key, details, created_at, updated_at) \
         VALUES (?, ?, 'balanced', 85, NULL, 1000, 800, NULL, 'visually_lossless', 0, 1, \
         'compression.report.lossy', ?, ?, ?)",
    )
    .bind("file-1")
    .bind("version-1")
    .bind("{\"note_key\":null,\"quality\":85,\"png_level\":null,\"saving_percent\":20.0}")
    .bind(now_ms)
    .bind(now_ms)
    .execute(app.db.pool())
    .await
    .expect("seed report");
    let _ = hash;

    let (status, body) = report_via_api(&app, "file-1", Some(OWNER)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["preset"], "balanced");
    assert_eq!(body["mode"], "visually_lossless");
    assert_eq!(body["quality"], 85);
    assert_eq!(body["original_size_bytes"], 1000);
    assert_eq!(body["compressed_size_bytes"], 800);
    assert_eq!(body["summary_key"], "compression.report.lossy");
    assert_eq!(body["details"]["saving_percent"], 20.0);

    // Another user gets 403 (owner-only); anonymous gets 401; an
    // unknown file is 404 (and never leaks whether it exists).
    let (status, _) = report_via_api(&app, "file-1", Some(OTHER)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = report_via_api(&app, "file-1", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = report_via_api(&app, "no-such-file", Some(OWNER)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn compress_job_balanced_jpeg_is_visually_lossless() {
    let app = stream4_app().await;
    seed_fixture(&app.db).await;
    // Source at quality 95 so the Balanced re-encode (Q85) saves.
    let jpeg = gradient_jpeg(512, 512, 95);
    let hash = seed_version(&app, "version-1", "file-2", "user-owner", &jpeg).await;
    run_job(&app, "compress", "file-2", "version-1", &hash).await;

    let (status, body) = report_via_api(&app, "file-2", Some(OWNER)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["preset"], "balanced");
    assert_eq!(body["mode"], "visually_lossless");
    assert_eq!(body["quality"], 85);
    assert_eq!(body["summary_key"], "compression.report.lossy");
    assert!(
        body["compressed_size_bytes"].as_u64().unwrap()
            < body["original_size_bytes"].as_u64().unwrap()
    );
    assert_eq!(body["original_size_bytes"], jpeg.len() as u64);
    // The report text is structured data: the quality that produced
    // the saving is always present, never a bare "% smaller".
    assert_eq!(body["details"]["quality"], 85);
    assert!(body["details"]["saving_percent"].as_f64().unwrap() > 0.0);
    let compressed_hash = body["compressed_blob_hash"]
        .as_str()
        .expect("derived blob hash");
    let stored = read_compressed_blob(&app, compressed_hash).await;
    assert_eq!(
        stored.len() as u64,
        body["compressed_size_bytes"].as_u64().unwrap()
    );
    // Re-encoded JPEG decodes and keeps the source dimensions.
    let decoded = image::load_from_memory(&stored).expect("compressed JPEG decodes");
    assert_eq!(decoded.width(), 512);
    assert_eq!(decoded.height(), 512);
}

#[tokio::test]
async fn compress_job_off_preset_stores_original() {
    let app = stream4_app().await;
    seed_fixture(&app.db).await;
    sqlx::query("UPDATE users SET compression_preset = 'off' WHERE id = 'user-owner'")
        .execute(app.db.pool())
        .await
        .expect("set preset off");
    let jpeg = gradient_jpeg(128, 128, 95);
    let hash = seed_version(&app, "version-1", "file-2", "user-owner", &jpeg).await;
    run_job(&app, "compress", "file-2", "version-1", &hash).await;

    let (status, body) = report_via_api(&app, "file-2", Some(OWNER)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["preset"], "off");
    assert_eq!(body["mode"], "off");
    assert_eq!(body["compressed_size_bytes"], body["original_size_bytes"]);
    assert!(body["compressed_blob_hash"].is_null());
    assert_eq!(body["details"]["note_key"], "compression.note.preset_off");
}

#[tokio::test]
async fn compress_job_lossless_png_keeps_pixels_identical() {
    let app = stream4_app().await;
    seed_fixture(&app.db).await;
    sqlx::query("UPDATE users SET compression_preset = 'lossless' WHERE id = 'user-owner'")
        .execute(app.db.pool())
        .await
        .expect("set preset lossless");
    // Deliberately inefficient PNG (fast compression, no filtering):
    // oxipng level 2 must find a real saving, losslessly.
    let png = gradient_png(256, 256);
    let hash = seed_version(&app, "version-1", "file-2", "user-owner", &png).await;
    run_job(&app, "compress", "file-2", "version-1", &hash).await;

    let (status, body) = report_via_api(&app, "file-2", Some(OWNER)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["preset"], "lossless");
    assert_eq!(body["mode"], "lossless");
    assert_eq!(body["png_level"], 2);
    assert_eq!(body["summary_key"], "compression.report.lossless");
    assert!(
        body["compressed_size_bytes"].as_u64().unwrap()
            < body["original_size_bytes"].as_u64().unwrap()
    );
    let compressed_hash = body["compressed_blob_hash"]
        .as_str()
        .expect("derived blob hash");
    let stored = read_compressed_blob(&app, compressed_hash).await;
    // Only bit-identical paths may be called "lossless": the pixels
    // must match exactly.
    let before = image::load_from_memory(&png)
        .expect("source decodes")
        .to_rgb8();
    let after = image::load_from_memory(&stored)
        .expect("compressed decodes")
        .to_rgb8();
    assert_eq!(before.as_raw(), after.as_raw());
}

#[tokio::test]
async fn compress_job_text_is_losslessly_zstd_compressed() {
    let app = stream4_app().await;
    seed_fixture(&app.db).await;
    let text = "The quick brown fox jumps over the lazy dog.\n".repeat(500);
    let hash = seed_version(&app, "version-1", "file-1", "user-owner", text.as_bytes()).await;
    run_job(&app, "compress", "file-1", "version-1", &hash).await;

    let (status, body) = report_via_api(&app, "file-1", Some(OWNER)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["mode"], "lossless");
    assert!(
        body["compressed_size_bytes"].as_u64().unwrap()
            < body["original_size_bytes"].as_u64().unwrap()
    );
    let compressed_hash = body["compressed_blob_hash"]
        .as_str()
        .expect("derived blob hash");
    let stored = read_compressed_blob(&app, compressed_hash).await;
    let round_trip = decompress_generic(&stored).expect("zstd round-trip");
    assert_eq!(round_trip, text.as_bytes());
}

#[tokio::test]
async fn compress_job_already_optimized_keeps_original() {
    let app = stream4_app().await;
    seed_fixture(&app.db).await;
    sqlx::query("UPDATE users SET compression_preset = 'lossless' WHERE id = 'user-owner'")
        .execute(app.db.pool())
        .await
        .expect("set preset lossless");
    // Pre-optimise with oxipng itself: the job's re-optimisation can
    // save nothing, so the original must be kept and reported as such.
    let png = solid_png(64, 64);
    let optimal = oxipng::optimize_from_memory(&png, &oxipng::Options::from_preset(2))
        .expect("pre-optimise fixture");
    let hash = seed_version(&app, "version-1", "file-2", "user-owner", &optimal).await;
    run_job(&app, "compress", "file-2", "version-1", &hash).await;

    let (status, body) = report_via_api(&app, "file-2", Some(OWNER)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["mode"], "already_optimized");
    assert_eq!(body["compressed_size_bytes"], body["original_size_bytes"]);
    assert!(body["compressed_blob_hash"].is_null());
    assert_eq!(body["summary_key"], "compression.report.already_optimized");
    assert_eq!(
        body["details"]["note_key"],
        "compression.note.already_optimized"
    );
}

#[tokio::test]
async fn compress_job_strips_exif_on_reencode() {
    let app = stream4_app().await;
    seed_fixture(&app.db).await;
    let jpeg = exif_jpeg();
    assert!(
        jpeg.windows(6).any(|window| window == b"Exif\0\0"),
        "fixture must carry Exif"
    );
    let hash = seed_version(&app, "version-1", "file-2", "user-owner", &jpeg).await;
    run_job(&app, "compress", "file-2", "version-1", &hash).await;

    let (status, body) = report_via_api(&app, "file-2", Some(OWNER)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["mode"], "visually_lossless");
    assert_eq!(body["metadata_stripped"], true);
    let compressed_hash = body["compressed_blob_hash"]
        .as_str()
        .expect("derived blob hash");
    let stored = read_compressed_blob(&app, compressed_hash).await;
    assert!(
        !stored.windows(6).any(|window| window == b"Exif\0\0"),
        "re-encoded JPEG must not carry an Exif APP1 segment"
    );
}

#[tokio::test]
async fn compress_job_webp_is_stored_as_is_and_lossy_webp_rejected() {
    let app = stream4_app().await;
    seed_fixture(&app.db).await;
    // Fixture WebP (written by the image crate's lossless encoder —
    // a fixture, not a lossy path under test).
    let img = image::DynamicImage::ImageRgb8({
        let mut frame = image::RgbImage::new(64, 64);
        for pixel in frame.pixels_mut() {
            *pixel = image::Rgb([40, 120, 200]);
        }
        frame
    });
    let mut webp = std::io::Cursor::new(Vec::new());
    img.write_to(&mut webp, image::ImageFormat::WebP)
        .expect("encode fixture WebP");
    let webp = webp.into_inner();
    let hash = seed_version(&app, "version-1", "file-2", "user-owner", &webp).await;
    run_job(&app, "compress", "file-2", "version-1", &hash).await;

    let (status, body) = report_via_api(&app, "file-2", Some(OWNER)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["mode"], "off");
    assert_eq!(body["compressed_size_bytes"], body["original_size_bytes"]);
    assert_eq!(
        body["details"]["note_key"],
        "compression.note.format_stored_as_is"
    );

    // NEGATIVE test (FR-C13): the image crate's default WebP encoder
    // is lossless-only and silently ignores quality, so lossy WebP
    // encoding is rejected at the entry point — it must never silently
    // produce a "lossy" WebP.
    let settings = resolve_preset("balanced", None).expect("balanced preset");
    let outcome = compress_bytes(&webp, Some("image/webp"), Some("webp"), &settings)
        .expect("webp entry point");
    assert_eq!(outcome.mode.as_str(), "off");
    let err = encode_webp_lossy(&webp, 85).expect_err("lossy WebP must be rejected");
    assert_eq!(err.message_key(), "compression.webp_lossy_unsupported");
}

#[tokio::test]
async fn compress_job_user_jpeg_quality_override_is_honoured_and_clamped() {
    let app = stream4_app().await;
    seed_fixture(&app.db).await;
    // Nested settings object, quality 70: the report must carry 70.
    sqlx::query(
        "UPDATE users SET settings = '{\"compression\": {\"jpeg_quality\": 70}}' \
         WHERE id = 'user-owner'",
    )
    .execute(app.db.pool())
    .await
    .expect("set jpeg_quality 70");
    let jpeg = gradient_jpeg(256, 256, 95);
    let hash = seed_version(&app, "version-1", "file-2", "user-owner", &jpeg).await;
    run_job(&app, "compress", "file-2", "version-1", &hash).await;
    let (status, body) = report_via_api(&app, "file-2", Some(OWNER)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["quality"], 70);

    // Out-of-range override (10) clamps to the 60–95 slider range
    // instead of failing or storing an invalid quality (NFR-C1).
    sqlx::query(
        "UPDATE users SET settings = '{\"compression\": {\"jpeg_quality\": 10}}' \
         WHERE id = 'user-owner'",
    )
    .execute(app.db.pool())
    .await
    .expect("set jpeg_quality 10");
    let hash = seed_version(&app, "version-2", "file-1", "user-owner", &jpeg).await;
    run_job(&app, "compress", "file-1", "version-2", &hash).await;
    let (status, body) = report_via_api(&app, "file-1", Some(OWNER)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["quality"], 60);
}
