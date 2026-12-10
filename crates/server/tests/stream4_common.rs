//! Shared harness for the Stream 4 (compression + media) integration
//! tests.
//!
//! Mirrors Stream 5's `common.rs` but merges the compression + media
//! routes instead of the Stream 5 ones. It reuses Stream 5's seed +
//! call helpers (this file belongs to Stream 4; `common.rs` itself is
//! Stream 5's and is not edited here).
//!
//! Fixture images are generated in-test with the `image` crate (no
//! binary fixtures checked in). The EXIF fixture is a real JPEG with a
//! minimal APP1 Exif segment spliced after SOI — decoders skip APP1,
//! so the image stays decodable while carrying a real Exif marker for
//! the strip test.

#![allow(dead_code)]
// Shared harness: this file is compiled as its own test target AND
// included by `media_api.rs` (`mod stream4_common`). Items used only
// through the latter look unused to the standalone target, so
// dead-code lints are silenced for this file only.

#[path = "common.rs"]
mod common;

// The re-export below is this harness's public API: different test
// targets use different subsets (`media_api` needs `seed_file`,
// `compression_api` only `seed_fixture`, others `call`/`call_raw`).
// No single target uses all of them, so the unused-imports lint is
// silenced here — removing names would break the other targets.
#[allow(unused_imports)]
pub use common::{call, call_raw, seed_file, seed_fixture, seed_folder, seed_user};

use std::collections::HashMap;
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::Arc;

use axum::Router;
use open_drive::routes::auth::test_auth_middleware;
use open_drive::routes::compression::routes as compression_routes;
use open_drive::routes::media::routes as media_routes;
use open_drive::state::AppState;
use open_drive_core::config::Config;
use open_drive_core::db::{Db, now_epoch_ms};
use open_drive_core::hash::hash_bytes;
use open_drive_core::storage::{BlobStore, LocalBlobStore};

/// A test app plus its database, config, blob store and temp dir.
pub struct Stream4App {
    pub app: Router,
    pub db: Db,
    pub config: Arc<Config>,
    pub blobs: LocalBlobStore,
    #[allow(dead_code)]
    pub dir: PathBuf,
}

/// Build a fresh app + database in a unique temp directory, with the
/// Stream 4 routes merged and the test-only auth middleware mounted.
pub async fn stream4_app() -> Stream4App {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system time")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("open-drive-stream4-test-{nanos}"));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let db_path = dir.join("test.db");
    let mut vars = HashMap::new();
    vars.insert(
        "OPEN_DRIVE_DATABASE_URL".to_string(),
        format!("sqlite://{}", db_path.display()),
    );
    vars.insert(
        "OPEN_DRIVE_SECRET_KEY".to_string(),
        "test-only-secret-key".to_string(),
    );
    let config = Arc::new(Config::from_map(&vars).expect("test config must load"));
    let db = Db::connect(&config).await.expect("migrations must apply");
    let blobs = LocalBlobStore::new(dir.join("blobs"));
    let state = AppState::new(config.clone(), db.clone(), blobs.clone());
    // Phase 1, Batch 6: the legacy `/v1` mount is gone — the
    // compression + media routes are served under `/api/v1` only.
    let app: Router<AppState> = Router::new().nest(
        "/api/v1",
        Router::new()
            .merge(compression_routes(state.clone()))
            .merge(media_routes(state.clone())),
    );
    let app = app
        .layer(axum::middleware::from_fn(test_auth_middleware))
        .with_state(state);
    Stream4App {
        app,
        db,
        config,
        blobs,
        dir,
    }
}

/// Seed a blob + version row for `bytes` under `file_id`, and point
/// `files.current_version_id` at it. Returns the BLAKE3 blob hash.
pub async fn seed_version(
    app: &Stream4App,
    version_id: &str,
    file_id: &str,
    owner_id: &str,
    bytes: &[u8],
) -> String {
    let hash = hash_bytes(bytes);
    let reader: std::pin::Pin<Box<dyn tokio::io::AsyncRead + Send>> =
        Box::pin(std::io::Cursor::new(bytes.to_vec()));
    app.blobs.put(&hash, reader).await.expect("seed blob");
    let now_ms = now_epoch_ms();
    // Upsert, not a plain INSERT: blobs are content-addressed and
    // deduped per user, so seeding the same bytes for a second version
    // (or file) of the same owner must not fail on the (owner_id,
    // hash) key — same shape as the upload path's
    // `finalize_transaction`.
    sqlx::query(
        "INSERT INTO blobs (owner_id, hash, size_bytes, ref_count, sha256, created_at) \
         VALUES (?, ?, ?, 1, NULL, ?) \
         ON CONFLICT(owner_id, hash) DO UPDATE SET ref_count = ref_count + 1",
    )
    .bind(owner_id)
    .bind(&hash)
    .bind(bytes.len() as i64)
    .bind(now_ms)
    .execute(app.db.pool())
    .await
    .expect("seed blobs row");
    // Version number: one higher than the file's current max, so a
    // test can seed a second version of the same file.
    let version_no: i64 =
        sqlx::query_scalar("SELECT COALESCE(MAX(version), 0) + 1 FROM versions WHERE file_id = ?")
            .bind(file_id)
            .fetch_one(app.db.pool())
            .await
            .expect("next version number");
    sqlx::query(
        "INSERT INTO versions (id, file_id, version, owner_id, blob_hash, size_bytes, created_by, created_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(version_id)
    .bind(file_id)
    .bind(version_no)
    .bind(owner_id)
    .bind(&hash)
    .bind(bytes.len() as i64)
    .bind(owner_id)
    .bind(now_ms)
    .execute(app.db.pool())
    .await
    .expect("seed versions row");
    sqlx::query("UPDATE files SET current_version_id = ? WHERE id = ?")
        .bind(version_id)
        .bind(file_id)
        .execute(app.db.pool())
        .await
        .expect("point current version");
    hash
}

/// One `files` classification row, for assertions (not the API shape).
#[derive(Debug, sqlx::FromRow)]
pub struct FileClassificationRow {
    pub detected_mime: Option<String>,
    pub extension_mime: Option<String>,
    pub category: String,
    pub mime_mismatch: i64,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub duration_secs: Option<f64>,
}

/// Read the stored classification + metadata for one file.
pub async fn file_classification(app: &Stream4App, file_id: &str) -> FileClassificationRow {
    sqlx::query_as(
        "SELECT detected_mime, extension_mime, category, mime_mismatch, \
         width, height, duration_secs FROM files WHERE id = ?",
    )
    .bind(file_id)
    .fetch_one(app.db.pool())
    .await
    .expect("read file classification")
}

/// A photographic-ish gradient image (compresses well as JPEG, badly
/// as PNG) — deterministic, no binary fixture.
pub fn gradient_jpeg(width: u32, height: u32, quality: u8) -> Vec<u8> {
    use image::codecs::jpeg::JpegEncoder;
    use image::{ImageEncoder, Rgb, RgbImage};
    let mut img = RgbImage::new(width, height);
    for (x, y, pixel) in img.enumerate_pixels_mut() {
        // Smooth gradients plus a high-frequency checker term, so the
        // source JPEG is large and a lower-quality re-encode saves.
        let checker = if (x / 4 + y / 4) % 2 == 0 { 24 } else { 0 };
        *pixel = Rgb([
            ((x * 255 / width.max(1)) as u8).wrapping_add(checker),
            ((y * 255 / height.max(1)) as u8).wrapping_add(checker),
            (((x + y) * 255 / (width + height).max(1)) as u8).wrapping_add(checker),
        ]);
    }
    let mut buf = Vec::new();
    JpegEncoder::new_with_quality(&mut buf, quality)
        .write_image(&img, width, height, image::ColorType::Rgb8.into())
        .expect("encode fixture JPEG");
    buf
}

/// A solid-colour PNG (optimises losslessly via oxipng).
pub fn solid_png(width: u32, height: u32) -> Vec<u8> {
    use image::{ImageFormat, Rgb, RgbImage};
    let mut img = RgbImage::new(width, height);
    for pixel in img.pixels_mut() {
        *pixel = Rgb([200, 30, 90]);
    }
    let mut buf = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(img)
        .write_to(&mut buf, ImageFormat::Png)
        .expect("encode fixture PNG");
    buf.into_inner()
}

/// A gradient PNG written deliberately inefficiently (fast compression,
/// no filtering), so oxipng level 2 has real work to do and the
/// lossless-PNG job produces a smaller file.
pub fn gradient_png(width: u32, height: u32) -> Vec<u8> {
    use image::codecs::png::{CompressionType, FilterType, PngEncoder};
    use image::{ImageEncoder, Rgb, RgbImage};
    let mut img = RgbImage::new(width, height);
    for (x, y, pixel) in img.enumerate_pixels_mut() {
        *pixel = Rgb([
            (x * 255 / width.max(1)) as u8,
            (y * 255 / height.max(1)) as u8,
            ((x + y) * 255 / (width + height).max(1)) as u8,
        ]);
    }
    let mut buf = Vec::new();
    PngEncoder::new_with_quality(&mut buf, CompressionType::Fast, FilterType::NoFilter)
        .write_image(&img, width, height, image::ColorType::Rgb8.into())
        .expect("encode fixture PNG");
    buf
}

/// The fixture JPEG with a minimal APP1 Exif segment spliced after
/// SOI: `Exif\0\0` + a TIFF header with zero IFD entries (no date, no
/// GPS — the marker's presence is what the strip test needs).
pub fn exif_jpeg() -> Vec<u8> {
    let jpeg = gradient_jpeg(64, 48, 95);
    debug_assert_eq!(&jpeg[0..2], &[0xFF, 0xD8]);
    // APP1 payload after the length field: "Exif\0\0" (6) + TIFF
    // header (8) + IFD entry count (2) + next-IFD offset (4) = 20;
    // the length field counts itself, so it is 22.
    let mut app1: Vec<u8> = Vec::with_capacity(24);
    app1.extend_from_slice(&[0xFF, 0xE1, 0x00, 0x16]);
    app1.extend_from_slice(b"Exif\0\0");
    app1.extend_from_slice(b"II*\0\x08\0\0\0");
    app1.extend_from_slice(&[0x00, 0x00]);
    app1.extend_from_slice(&[0x00, 0x00, 0x00, 0x00]);
    let mut out = Vec::with_capacity(jpeg.len() + app1.len());
    out.extend_from_slice(&jpeg[0..2]);
    out.extend_from_slice(&app1);
    out.extend_from_slice(&jpeg[2..]);
    out
}

/// Minimal PCM WAV: `secs` seconds of 8 kHz 16-bit mono sine.
pub fn wav_bytes(secs: u32) -> Vec<u8> {
    let sample_rate: u32 = 8000;
    let samples = sample_rate * secs;
    let data_bytes = samples * 2;
    let mut out = Vec::with_capacity(44 + data_bytes as usize);
    // Plain nested fns (not closures): the old `push_u32`/`push_u16`
    // closures both borrowed `out` mutably and clashed with the direct
    // `extend_from_slice` calls (E0499). Taking `out` as a parameter
    // borrows it only for each call.
    fn push_u32(out: &mut Vec<u8>, value: u32) {
        out.extend_from_slice(&value.to_le_bytes());
    }
    fn push_u16(out: &mut Vec<u8>, value: u16) {
        out.extend_from_slice(&value.to_le_bytes());
    }
    out.extend_from_slice(b"RIFF");
    push_u32(&mut out, 36 + data_bytes);
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    push_u32(&mut out, 16);
    push_u16(&mut out, 1);
    push_u16(&mut out, 1);
    push_u32(&mut out, sample_rate);
    push_u32(&mut out, sample_rate * 2);
    push_u16(&mut out, 2);
    push_u16(&mut out, 16);
    out.extend_from_slice(b"data");
    push_u32(&mut out, data_bytes);
    for index in 0..samples {
        let phase = index as f32 / sample_rate as f32 * 440.0 * std::f32::consts::TAU;
        let sample = (phase.sin() * (i16::MAX as f32) * 0.5) as i16;
        out.extend_from_slice(&sample.to_le_bytes());
    }
    out
}

/// Run one Stream 4 job (`compress` or `thumbnails`) synchronously
/// against the test app's database + blob store.
pub async fn run_job(
    app: &Stream4App,
    kind: &str,
    file_id: &str,
    version_id: &str,
    blob_hash: &str,
) {
    use open_drive_core::services::job_handlers::{JobCtx, dispatch};
    let ctx = JobCtx::new(app.config.clone(), app.db.clone(), app.blobs.clone());
    dispatch(
        kind,
        serde_json::json!({
            "file_id": file_id,
            "version_id": version_id,
            "blob_hash": blob_hash,
        }),
        &ctx,
    )
    .await
    .expect("job must succeed");
}

/// `GET /api/v1/files/{id}/compression` as `user` (`None` = anonymous).
pub async fn report_via_api(
    app: &Stream4App,
    file_id: &str,
    user: Option<(&str, bool)>,
) -> (axum::http::StatusCode, serde_json::Value) {
    common::call(
        &app.app,
        axum::http::Method::GET,
        &format!("/api/v1/files/{file_id}/compression"),
        user,
        None,
    )
    .await
}

/// `GET /api/v1/files/{id}/thumbnail?size={size}` as `user`, raw bytes.
pub async fn thumbnail_via_api(
    app: &Stream4App,
    file_id: &str,
    size: Option<u32>,
    user: Option<(&str, bool)>,
) -> (axum::http::StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let uri = match size {
        Some(size) => format!("/api/v1/files/{file_id}/thumbnail?size={size}"),
        None => format!("/api/v1/files/{file_id}/thumbnail"),
    };
    common::call_raw(&app.app, axum::http::Method::GET, &uri, user, None, &[]).await
}

/// A minimal MP4: a 24-byte `ftyp` box with major brand `isom`,
/// then padding. `infer` 0.16's `is_mp4` needs bytes 4..8 to be
/// `ftyp` and bytes 8..12 to be a known brand (`isom` is one).
pub fn mp4_bytes() -> Vec<u8> {
    let mut bytes = vec![0u8; 64];
    bytes[0..4].copy_from_slice(&24u32.to_be_bytes());
    bytes[4..8].copy_from_slice(b"ftyp");
    bytes[8..12].copy_from_slice(b"isom");
    bytes
}

/// Bytes `infer` recognises as a ZIP archive (used for the
/// `.jpg`-that-is-really-an-archive mime-mismatch case).
pub fn zip_bytes() -> Vec<u8> {
    let mut bytes = b"PK\x03\x04".to_vec();
    bytes.extend(std::iter::repeat_n(0u8, 64));
    bytes
}
