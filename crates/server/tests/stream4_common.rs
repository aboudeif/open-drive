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
use open_drive::routes::api_v1::routes as api_v1_routes;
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
    // Phase 2 item 2.7: the `/api/v1`-only routes (jobs status
    // endpoints) are merged here too, so the jobs API suite can use
    // this harness.
    let app: Router<AppState> = Router::new().nest(
        "/api/v1",
        Router::new()
            .merge(compression_routes(state.clone()))
            .merge(media_routes(state.clone()))
            .merge(api_v1_routes(state.clone())),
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
    pub artist: Option<String>,
    pub album: Option<String>,
    pub title: Option<String>,
    pub track_no: Option<i64>,
    pub date_taken: Option<i64>,
    pub has_gps: i64,
    pub gps_latitude: Option<f64>,
    pub gps_longitude: Option<f64>,
    pub orientation: Option<i64>,
    pub camera: Option<String>,
    pub codec: Option<String>,
    pub has_artwork: i64,
}

/// Read the stored classification + metadata for one file.
pub async fn file_classification(app: &Stream4App, file_id: &str) -> FileClassificationRow {
    sqlx::query_as(
        "SELECT detected_mime, extension_mime, category, mime_mismatch, \
         width, height, duration_secs, artist, album, title, track_no, \
         date_taken, has_gps, gps_latitude, gps_longitude, orientation, \
         camera, codec, has_artwork FROM files WHERE id = ?",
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
    solid_png_rgb(width, height, [200, 30, 90])
}

/// A solid-colour PNG with an explicit colour: distinct contents
/// for the thumbnail-staleness test (v1 red, v2 green).
pub fn solid_png_rgb(width: u32, height: u32, rgb: [u8; 3]) -> Vec<u8> {
    use image::{ImageFormat, Rgb, RgbImage};
    let mut img = RgbImage::new(width, height);
    for pixel in img.pixels_mut() {
        *pixel = Rgb(rgb);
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

/// A minimal valid MP4: `ftyp` + `moov` (`mvhd` v0, timescale 1000,
/// duration 5000 ticks = 5 s) + one `trak` (`tkhd` v0, 640x360) +
/// `mdia/minf/stbl/stsd` naming `avc1`. `infer` 0.16's `is_mp4`
/// needs bytes 4..8 to be `ftyp` and bytes 8..12 to be a known brand
/// (`isom` is one); the `moov` makes it a real file for the Phase 2
/// video-metadata parser (not the old bare-`ftyp` stub).
pub fn mp4_bytes() -> Vec<u8> {
    mp4_bytes_with_udta(None)
}

/// A minimal valid MP4, as [`mp4_bytes`], plus an optional `udta`
/// child box inside `moov` (cover-art tests pass a
/// `meta/ilst/covr` tree here).
fn mp4_bytes_with_udta(udta: Option<&[u8]>) -> Vec<u8> {
    fn push_box(out: &mut Vec<u8>, fourcc: &[u8; 4], body: &[u8]) {
        let size = u32::try_from(8 + body.len()).expect("fixture box fits in u32");
        out.extend_from_slice(&size.to_be_bytes());
        out.extend_from_slice(fourcc);
        out.extend_from_slice(body);
    }
    let mut mvhd = Vec::new();
    mvhd.extend_from_slice(&[0, 0, 0, 0]);
    mvhd.extend_from_slice(&0u32.to_be_bytes());
    mvhd.extend_from_slice(&0u32.to_be_bytes());
    mvhd.extend_from_slice(&1000u32.to_be_bytes());
    mvhd.extend_from_slice(&5000u32.to_be_bytes());
    mvhd.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    mvhd.extend_from_slice(&0x0100u16.to_be_bytes());
    mvhd.extend_from_slice(&[0, 0]);
    mvhd.extend_from_slice(&[0; 8]);
    mvhd.extend_from_slice(&[0; 36]);
    mvhd.extend_from_slice(&[0; 24]);
    mvhd.extend_from_slice(&1u32.to_be_bytes());
    let mut tkhd = Vec::new();
    tkhd.extend_from_slice(&[0, 0, 0, 7]);
    tkhd.extend_from_slice(&0u32.to_be_bytes());
    tkhd.extend_from_slice(&0u32.to_be_bytes());
    tkhd.extend_from_slice(&1u32.to_be_bytes());
    tkhd.extend_from_slice(&0u32.to_be_bytes());
    tkhd.extend_from_slice(&5000u32.to_be_bytes());
    tkhd.extend_from_slice(&[0; 8]);
    tkhd.extend_from_slice(&0u16.to_be_bytes());
    tkhd.extend_from_slice(&0u16.to_be_bytes());
    tkhd.extend_from_slice(&0u16.to_be_bytes());
    tkhd.extend_from_slice(&0u16.to_be_bytes());
    tkhd.extend_from_slice(&[0; 36]);
    tkhd.extend_from_slice(&(640u32 << 16).to_be_bytes());
    tkhd.extend_from_slice(&(360u32 << 16).to_be_bytes());
    let mut stsd_entry = Vec::new();
    stsd_entry.extend_from_slice(&[0; 6]);
    stsd_entry.extend_from_slice(&1u16.to_be_bytes());
    stsd_entry.extend_from_slice(&[0; 78]);
    let mut stsd_body = Vec::new();
    stsd_body.extend_from_slice(&[0, 0, 0, 0]);
    stsd_body.extend_from_slice(&1u32.to_be_bytes());
    push_box(&mut stsd_body, b"avc1", &stsd_entry);
    let mut stbl_body = Vec::new();
    push_box(&mut stbl_body, b"stsd", &stsd_body);
    let mut minf_body = Vec::new();
    push_box(&mut minf_body, b"stbl", &stbl_body);
    let mut mdia_body = Vec::new();
    push_box(&mut mdia_body, b"minf", &minf_body);
    let mut trak_body = Vec::new();
    push_box(&mut trak_body, b"tkhd", &tkhd);
    push_box(&mut trak_body, b"mdia", &mdia_body);
    let mut moov_body = Vec::new();
    push_box(&mut moov_body, b"mvhd", &mvhd);
    push_box(&mut moov_body, b"trak", &trak_body);
    if let Some(udta) = udta {
        push_box(&mut moov_body, b"udta", udta);
    }
    let mut out = Vec::new();
    let mut ftyp_body = Vec::new();
    ftyp_body.extend_from_slice(b"isom");
    ftyp_body.extend_from_slice(&0x200u32.to_be_bytes());
    ftyp_body.extend_from_slice(b"isom");
    ftyp_body.extend_from_slice(b"iso2");
    push_box(&mut out, b"ftyp", &ftyp_body);
    push_box(&mut out, b"moov", &moov_body);
    out
}

/// A `udta` body carrying `meta/ilst/covr/data` with `cover` as the
/// payload (the `data` type indicator is 14 = PNG; the extractor
/// trusts the magic, not the indicator).
fn covr_udta(cover: &[u8]) -> Vec<u8> {
    fn push_box(out: &mut Vec<u8>, fourcc: &[u8; 4], body: &[u8]) {
        let size = u32::try_from(8 + body.len()).expect("fixture box fits in u32");
        out.extend_from_slice(&size.to_be_bytes());
        out.extend_from_slice(fourcc);
        out.extend_from_slice(body);
    }
    let mut data_body = Vec::new();
    data_body.extend_from_slice(&[0, 0, 0, 0]); // version/flags
    data_body.extend_from_slice(&14u32.to_be_bytes()); // type: PNG
    data_body.extend_from_slice(&[0, 0, 0, 0]); // locale
    data_body.extend_from_slice(cover);
    let mut covr_body = Vec::new();
    push_box(&mut covr_body, b"data", &data_body);
    let mut ilst_body = Vec::new();
    push_box(&mut ilst_body, b"covr", &covr_body);
    let mut meta_body = Vec::new();
    meta_body.extend_from_slice(&[0, 0, 0, 0]); // version/flags
    push_box(&mut meta_body, b"ilst", &ilst_body);
    let mut udta_body = Vec::new();
    push_box(&mut udta_body, b"meta", &meta_body);
    udta_body
}

/// A minimal valid MP4 with an embedded `covr` cover image (Phase 2
/// item 2.3): the same `moov` as [`mp4_bytes`] plus
/// `udta/meta/ilst/covr/data` carrying a 32x24 solid PNG.
pub fn mp4_with_cover_bytes() -> Vec<u8> {
    let cover = solid_png(32, 24);
    mp4_bytes_with_udta(Some(&covr_udta(&cover)))
}

/// A minimal WebM with an embedded attached picture (Phase 2 item
/// 2.3): EBML header with DocType `webm` (so magic detection
/// classifies it as video) + Segment(Info(TimestampScale, Duration),
/// Tracks(video 640x360), Attachments(AttachedFile(image/png,
/// 32x24 solid PNG))). EBML helpers are duplicated from the core
/// unit-test builders (same pattern as the MP4 builder above).
pub fn webm_with_cover_bytes() -> Vec<u8> {
    fn ebml_vint(value: u64) -> Vec<u8> {
        let mut width = 1;
        while width < 8 && value >= (1u64 << (7 * width)) {
            width += 1;
        }
        let mut out = vec![0u8; width];
        let mut remaining = value;
        for byte in out.iter_mut().rev() {
            *byte = (remaining & 0xFF) as u8;
            remaining >>= 8;
        }
        out[0] |= 1u8 << (8 - width);
        out
    }
    fn ebml_element(id: &[u8], payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(id);
        out.extend_from_slice(&ebml_vint(payload.len() as u64));
        out.extend_from_slice(payload);
        out
    }
    fn ebml_uint(mut value: u64) -> Vec<u8> {
        let mut bytes = Vec::new();
        loop {
            bytes.push((value & 0xFF) as u8);
            value >>= 8;
            if value == 0 {
                break;
            }
        }
        bytes.reverse();
        bytes
    }
    let mut header = Vec::new();
    header.extend(ebml_element(&[0x42, 0x82], b"webm")); // DocType
    header.extend(ebml_element(&[0x42, 0x87], &ebml_uint(1))); // DocTypeVersion
    header.extend(ebml_element(&[0x42, 0x85], &ebml_uint(1))); // DocTypeReadVersion
    let mut info = Vec::new();
    info.extend(ebml_element(&[0x2A, 0xD7, 0xB1], &ebml_uint(1_000_000)));
    info.extend(ebml_element(&[0x44, 0x89], &5000.0f64.to_be_bytes()));
    let mut video = Vec::new();
    video.extend(ebml_element(&[0xB0], &ebml_uint(640)));
    video.extend(ebml_element(&[0xBA], &ebml_uint(360)));
    let mut entry = Vec::new();
    entry.extend(ebml_element(&[0x83], &ebml_uint(1))); // video
    entry.extend(ebml_element(&[0x86], b"V_VP9"));
    entry.extend(ebml_element(&[0xE0], &video));
    let mut tracks = Vec::new();
    tracks.extend(ebml_element(&[0xAE], &entry));
    let cover = solid_png(32, 24);
    let mut file = Vec::new();
    file.extend(ebml_element(&[0x46, 0x60], b"image/png")); // FileMimeType
    file.extend(ebml_element(&[0x46, 0x5C], &cover)); // FileData
    let mut attachments = Vec::new();
    attachments.extend(ebml_element(&[0x61, 0xA7], &file)); // AttachedFile
    let mut segment = Vec::new();
    segment.extend(ebml_element(&[0x15, 0x49, 0xA9, 0x66], &info));
    segment.extend(ebml_element(&[0x16, 0x54, 0xAE, 0x6B], &tracks));
    segment.extend(ebml_element(&[0x19, 0x41, 0xA4, 0x69], &attachments));
    let mut out = Vec::new();
    out.extend(ebml_element(&[0x1A, 0x45, 0xDF, 0xA3], &header)); // EBML
    out.extend(ebml_element(&[0x18, 0x53, 0x80, 0x67], &segment));
    out
}

/// MP3 fixture: silent MPEG-1 Layer III frames (128 kbps, 44.1 kHz,
/// 417 bytes each) + a 128-byte ID3v1 tag at end-of-file (title
/// `Test Song`, artist `Test Artist`). Longer than the 8 KiB sniff,
/// so the tag sits past the finalize sniff window (item 2.8).
pub fn mp3_with_id3v1_bytes() -> Vec<u8> {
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

/// MP3 fixture with an ID3v2.3 APIC front-cover frame carrying a
/// small PNG (item 2.4), followed by silent MPEG frames.
pub fn mp3_with_artwork_bytes() -> Vec<u8> {
    let png = solid_png(32, 24);
    let mut apic = Vec::new();
    apic.push(0u8); // text encoding: ISO-8859-1
    apic.extend_from_slice(b"image/png\0");
    apic.push(0x03); // front cover
    apic.push(0u8); // empty description
    apic.extend_from_slice(&png);
    let mut frame = Vec::new();
    frame.extend_from_slice(b"APIC");
    frame.extend_from_slice(&(apic.len() as u32).to_be_bytes());
    frame.extend_from_slice(&[0, 0]);
    frame.extend_from_slice(&apic);
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"ID3");
    bytes.extend_from_slice(&[3, 0, 0]);
    let size = frame.len() as u32;
    bytes.extend_from_slice(&[
        ((size >> 21) & 0x7F) as u8,
        ((size >> 14) & 0x7F) as u8,
        ((size >> 7) & 0x7F) as u8,
        (size & 0x7F) as u8,
    ]);
    bytes.extend_from_slice(&frame);
    for _ in 0..8 {
        bytes.extend_from_slice(&[0xFF, 0xFB, 0x90, 0x00]);
        bytes.extend(std::iter::repeat_n(0u8, 417 - 4));
    }
    bytes
}

/// The fixture JPEG with a full APP1 Exif segment: Orientation 6,
/// Make `Canon`, Model `EOS 5D Mark IV`, DateTime `2026:01:02
/// 03:04:05`, and GPS 37°46'30"N, 122°25'10"W (Phase 2 items 2.5,
/// 2.9). Same TIFF layout as the core unit-test builder.
pub fn exif_jpeg_rich() -> Vec<u8> {
    fn push_u16(out: &mut Vec<u8>, value: u16) {
        out.extend_from_slice(&value.to_le_bytes());
    }
    fn push_u32(out: &mut Vec<u8>, value: u32) {
        out.extend_from_slice(&value.to_le_bytes());
    }
    fn entry(out: &mut Vec<u8>, tag: u16, typ: u16, count: u32, value: u32) {
        push_u16(out, tag);
        push_u16(out, typ);
        push_u32(out, count);
        push_u32(out, value);
    }
    /// TIFF type codes: ASCII = 2, SHORT = 3, LONG = 4, RATIONAL = 5.
    const ASCII: u16 = 2;
    const SHORT: u16 = 3;
    const LONG: u16 = 4;
    const RATIONAL: u16 = 5;
    let mut tiff = Vec::new();
    tiff.extend_from_slice(b"II*\0");
    push_u32(&mut tiff, 8); // IFD0 offset
    // IFD0: 5 entries (66 bytes); data area starts at 8 + 66.
    let data_start: u32 = 8 + 2 + 5 * 12 + 4;
    let make_offset = data_start;
    let model_offset = make_offset + 6; // "Canon\0"
    let datetime_offset = model_offset + 15; // "EOS 5D Mark IV\0"
    let gps_ifd_offset = datetime_offset + 20; // "2026:01:02 03:04:05\0"
    push_u16(&mut tiff, 5);
    entry(&mut tiff, 0x0112, SHORT, 1, 6); // Orientation, inline
    entry(&mut tiff, 0x010F, ASCII, 6, make_offset);
    entry(&mut tiff, 0x0110, ASCII, 15, model_offset);
    entry(&mut tiff, 0x8825, LONG, 1, gps_ifd_offset); // GPSInfo
    entry(&mut tiff, 0x0132, ASCII, 20, datetime_offset); // DateTime
    push_u32(&mut tiff, 0); // next IFD: none
    tiff.extend_from_slice(b"Canon\0");
    tiff.extend_from_slice(b"EOS 5D Mark IV\0");
    tiff.extend_from_slice(b"2026:01:02 03:04:05\0");
    debug_assert_eq!(tiff.len() as u32, gps_ifd_offset);
    let lat_offset = gps_ifd_offset + 2 + 4 * 12 + 4;
    let lon_offset = lat_offset + 3 * 8;
    push_u16(&mut tiff, 4);
    entry(
        &mut tiff,
        0x0001,
        ASCII,
        2,
        u32::from_le_bytes([b'N', 0, 0, 0]),
    );
    entry(&mut tiff, 0x0002, RATIONAL, 3, lat_offset);
    entry(
        &mut tiff,
        0x0003,
        ASCII,
        2,
        u32::from_le_bytes([b'W', 0, 0, 0]),
    );
    entry(&mut tiff, 0x0004, RATIONAL, 3, lon_offset);
    push_u32(&mut tiff, 0); // next IFD: none
    for rational in [37u32, 46, 30, 122, 25, 10] {
        push_u32(&mut tiff, rational);
        push_u32(&mut tiff, 1);
    }
    let jpeg = gradient_jpeg(64, 48, 95);
    debug_assert_eq!(&jpeg[0..2], &[0xFF, 0xD8]);
    let mut app1: Vec<u8> = Vec::with_capacity(10 + tiff.len());
    app1.extend_from_slice(&[0xFF, 0xE1]);
    let length = u16::try_from(2 + 6 + tiff.len()).expect("EXIF segment fits");
    app1.extend_from_slice(&length.to_be_bytes());
    app1.extend_from_slice(b"Exif\0\0");
    app1.extend_from_slice(&tiff);
    let mut out = Vec::with_capacity(jpeg.len() + app1.len());
    out.extend_from_slice(&jpeg[0..2]);
    out.extend_from_slice(&app1);
    out.extend_from_slice(&jpeg[2..]);
    out
}

/// Bytes `infer` recognises as a ZIP archive (used for the
/// `.jpg`-that-is-really-an-archive mime-mismatch case).
pub fn zip_bytes() -> Vec<u8> {
    let mut bytes = b"PK\x03\x04".to_vec();
    bytes.extend(std::iter::repeat_n(0u8, 64));
    bytes
}
