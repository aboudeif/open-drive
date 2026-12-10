//! Compression service (doc 02 FR-C1–C15, FR-C9; doc 03 §2.6, §6 step 3.6).
//!
//! Presets are **data**, not code (NFR-C5): they live in
//! `crates/core/data/compression-presets.json` and are loaded by
//! [`load_presets`]. No preset table, quality value or MIME list is
//! inlined in this file. Numeric limits come from `config.rs` (NFR-C1/C4).
//!
//! Honesty rules enforced here (doc 02 conventions, FR-C9):
//! - Only bit-identical paths may be reported as `lossless`. JPEG
//!   re-encodes at a quality setting are `visually_lossless` — pixels
//!   changed, difference not visible at normal viewing — and the report
//!   always carries the quality setting that produced them.
//! - A bare "% smaller" is never produced: [`CompressionReport`] carries
//!   the quality/level, the mode, and a locale `summary_key` with
//!   structured parameters; the UI renders the sentence from locale
//!   files (NFR-C2).
//! - Saving below [`COMPRESSION_MIN_SAVING_PERCENT`] (or growth) means
//!   the original is kept and the report says `already_optimized`.
//!
//! WebP (FR-C13): the `image` crate's default WebP encoder is
//! lossless-only and silently ignores quality. This codebase therefore
//! never encodes WebP: [`encode_webp_lossy`] and the WebP arm of
//! [`encode_image`] always return an error, and WebP/AVIF uploads are
//! stored as-is (FR-C2). See the negative tests at the bottom of this
//! file.
//!
//! JPEG lossless (FR-C3): the pinned `mozjpeg` crate exposes no
//! DCT-coefficient API, so a jpegtran-style coefficient-preserving
//! re-encode cannot be expressed through it. Any pixel re-encode would
//! break the zero-pixel-change guarantee, so the Lossless-only JPEG
//! path keeps the file byte-identical and reports `lossless` with the
//! note key `compression.note.jpeg_lossless_passthrough`. PNG lossless
//! optimisation is real (oxipng). Revisit when a coefficient API is
//! available (see the `encode_jpeg_lossless` docs).

use std::io::Cursor;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Sqlite, SqlitePool, Transaction};

use crate::config::{
    COMPRESSION_MIN_SAVING_PERCENT, GENERIC_COMPRESS_MIN_BYTES, JPEG_QUALITY_DEFAULT,
    JPEG_QUALITY_MAX, JPEG_QUALITY_MIN, MEDIA_SNIFF_BYTES, PNG_OPTIMIZATION_DEFAULT,
    PNG_OPTIMIZATION_MAX, PNG_OPTIMIZATION_MIN, ZSTD_LEVEL,
};
use crate::db::now_epoch_ms;
use crate::error::{AppError, AppResult};

// ---------------------------------------------------------------------------
// Presets (data file)
// ---------------------------------------------------------------------------

/// Version of the presets data file this code understands.
const PRESETS_FILE_VERSION: u32 = 1;

/// The presets data file, embedded at compile time (NFR-C5).
const PRESETS_JSON: &str = include_str!("../../data/compression-presets.json");

/// One preset row from the data file.
#[derive(Debug, Clone, Deserialize)]
struct PresetEntry {
    name: String,
    jpeg_quality: Option<u8>,
    png_level: Option<u8>,
    strip_metadata: bool,
    keep_original: bool,
    #[allow(dead_code)]
    summary_key: String,
}

/// Generic-compression (zstd) gating lists from the data file.
#[derive(Debug, Clone, Deserialize)]
struct GenericCompressionData {
    compressible_mime_prefixes: Vec<String>,
    compressible_mime_types: Vec<String>,
    compressible_extensions: Vec<String>,
    skip_extensions: Vec<String>,
    /// Extensions of archive/encrypted containers (the archive subset
    /// of `skip_extensions`): a file wearing one of these is never
    /// zstd-compressed, even when its sniffed MIME is a compressible
    /// type (FR-C7 fail-closed — the name claims a container, so the
    /// bytes are not treated as plain text). Only these veto a
    /// compressible MIME; the other skip-list extensions (media,
    /// documents) do not, because the MIME allow-lists already decide
    /// those and magic wins over the name.
    archive_extensions: Vec<String>,
    /// MIME types that are archives, already-compressed containers, or
    /// encrypted payloads: zstd must never be applied to them (FR-C7,
    /// FR-C15). The list is data, not code, because the set of archive
    /// formats is a fact about file formats, not a tunable preset; it
    /// lives in the data file with the other gating lists.
    archive_mime_types: Vec<String>,
}

/// The parsed presets data file.
#[derive(Debug, Clone, Deserialize)]
struct PresetsFile {
    version: u32,
    presets: Vec<PresetEntry>,
    generic_compression: GenericCompressionData,
}

/// Load and validate the presets data file. Private: the only
/// callers are inside this module, and the return type is private
/// too — a `pub(crate)` fn returning it would still trip
/// `private_interfaces` (E0446).
fn load_presets() -> AppResult<PresetsFile> {
    let file: PresetsFile = serde_json::from_str(PRESETS_JSON)?;
    if file.version != PRESETS_FILE_VERSION {
        return Err(AppError::validation_failed(
            "compression.presets_version_mismatch",
        ));
    }
    // The expected preset names come from the `CompressionPreset` enum
    // (the single source of truth for preset names), never a re-listed
    // literal array.
    for preset in [
        CompressionPreset::Off,
        CompressionPreset::Lossless,
        CompressionPreset::Balanced,
        CompressionPreset::Maximum,
    ] {
        if !file
            .presets
            .iter()
            .any(|entry| entry.name == preset.as_str())
        {
            return Err(AppError::validation_failed(
                "compression.presets_missing_preset",
            ));
        }
    }
    Ok(file)
}

// ---------------------------------------------------------------------------
// Preset names and resolved settings
// ---------------------------------------------------------------------------

/// Compression presets (FR-C1). The stored string is the contract with
/// the `users.compression_preset` column and the data file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompressionPreset {
    Off,
    Lossless,
    Balanced,
    Maximum,
}

impl CompressionPreset {
    /// The stored string form.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Lossless => "lossless",
            Self::Balanced => "balanced",
            Self::Maximum => "maximum",
        }
    }

    /// Parse a stored string. Unknown names are a validation error.
    pub fn from_db_value(value: &str) -> AppResult<Self> {
        match value {
            "off" => Ok(Self::Off),
            "lossless" => Ok(Self::Lossless),
            "balanced" => Ok(Self::Balanced),
            "maximum" => Ok(Self::Maximum),
            _ => Err(AppError::validation_failed("compression.unknown_preset")),
        }
    }
}

/// Per-user advanced compression settings (FR-C6), read from the
/// `compression` object inside `users.settings` JSON (the typed
/// `PUT /api/v1/settings/compression` endpoint writes them; top-level
/// keys are also accepted as a fallback). Every field is optional;
/// missing fields fall
/// back to the preset row from the data file.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct UserCompressionSettings {
    pub jpeg_quality: Option<u8>,
    pub png_level: Option<u8>,
    pub strip_metadata: Option<bool>,
    pub keep_original: Option<bool>,
}

/// Parse the compression settings out of a `users.settings` JSON blob.
pub fn parse_user_settings(settings_json: Option<&str>) -> AppResult<UserCompressionSettings> {
    let Some(raw) = settings_json else {
        return Ok(UserCompressionSettings::default());
    };
    if raw.trim().is_empty() {
        return Ok(UserCompressionSettings::default());
    }
    let value: Value = serde_json::from_str(raw)?;
    let target = value.get("compression").cloned().unwrap_or(value);
    Ok(serde_json::from_value(target).unwrap_or_default())
}

/// A preset with every value resolved: the data-file row plus the user's
/// per-format overrides, clamped to the documented ranges (FR-C6).
#[derive(Debug, Clone)]
pub struct ResolvedPreset {
    pub preset: CompressionPreset,
    /// JPEG quality actually used (60–95). Unused for Off / Lossless.
    pub jpeg_quality: u8,
    /// PNG optimisation level actually used (0–6). Unused for Off.
    pub png_level: u8,
    /// Strip EXIF/GPS on re-encode (FR-C11).
    pub strip_metadata: bool,
    /// Keep the original file alongside the compressed copy (FR-C10, D8).
    pub keep_original: bool,
}

/// Resolve a preset name + user settings into concrete values.
pub fn resolve_preset(preset_name: &str, settings_json: Option<&str>) -> AppResult<ResolvedPreset> {
    let preset = CompressionPreset::from_db_value(preset_name)?;
    let file = load_presets()?;
    let entry = file
        .presets
        .iter()
        .find(|entry| entry.name == preset_name)
        .ok_or_else(|| AppError::validation_failed("compression.unknown_preset"))?;
    let overrides = parse_user_settings(settings_json)?;
    Ok(ResolvedPreset {
        preset,
        jpeg_quality: overrides
            .jpeg_quality
            .or(entry.jpeg_quality)
            .unwrap_or(JPEG_QUALITY_DEFAULT)
            .clamp(JPEG_QUALITY_MIN, JPEG_QUALITY_MAX),
        png_level: overrides
            .png_level
            .or(entry.png_level)
            .unwrap_or(PNG_OPTIMIZATION_DEFAULT)
            .clamp(PNG_OPTIMIZATION_MIN, PNG_OPTIMIZATION_MAX),
        strip_metadata: overrides.strip_metadata.unwrap_or(entry.strip_metadata),
        keep_original: overrides.keep_original.unwrap_or(entry.keep_original),
    })
}

// ---------------------------------------------------------------------------
// Honest reporting (FR-C9)
// ---------------------------------------------------------------------------

/// How a compression run actually turned out. The stored string is the
/// contract with the `compression_reports.mode` column and the UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompressionMode {
    /// Bit-identical pixels (zstd, oxipng, or the lossless JPEG
    /// passthrough). Only this mode may be called "lossless".
    Lossless,
    /// Pixels changed; difference not visible at normal viewing. Always
    /// reported together with the quality setting that produced it.
    VisuallyLossless,
    /// Saving below the threshold (or growth): the original was kept.
    AlreadyOptimized,
    /// No compression applied (preset Off, stored-as-is format, or a
    /// type zstd must skip). See `details.note_key` for the reason.
    Off,
}

impl CompressionMode {
    /// The stored string form.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Lossless => "lossless",
            Self::VisuallyLossless => "visually_lossless",
            Self::AlreadyOptimized => "already_optimized",
            Self::Off => "off",
        }
    }

    /// Parse a stored string.
    pub fn from_db_value(value: &str) -> AppResult<Self> {
        match value {
            "lossless" => Ok(Self::Lossless),
            "visually_lossless" => Ok(Self::VisuallyLossless),
            "already_optimized" => Ok(Self::AlreadyOptimized),
            "off" => Ok(Self::Off),
            _ => Err(AppError::validation_failed("compression.unknown_mode")),
        }
    }
}

/// Scale factor turning a 0.0–1.0 fraction into a percent.
const PERCENT_SCALE: f64 = 100.0;

/// The per-file-version compression report (FR-C9). `details` carries
/// structured parameters (quality, saving, note key) for the UI to render
/// through locale files; it never contains free user-facing text (NFR-C2)
/// and never contains secrets (FR-L8).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompressionReport {
    pub file_id: String,
    pub version_id: String,
    pub preset: String,
    pub quality: Option<u8>,
    pub png_level: Option<u8>,
    pub original_size_bytes: u64,
    pub compressed_size_bytes: u64,
    pub compressed_blob_hash: Option<String>,
    pub mode: CompressionMode,
    pub metadata_stripped: bool,
    pub icc_preserved: bool,
    pub summary_key: String,
    pub details: Value,
}

/// Saving as a percent of the original size, or `None` for an empty
/// original. Negative when the compressed copy is larger.
fn saving_percent_for(original_size_bytes: u64, compressed_size_bytes: u64) -> Option<f32> {
    if original_size_bytes == 0 {
        return None;
    }
    let fraction = compressed_size_bytes as f64 / original_size_bytes as f64;
    Some(((1.0 - fraction) * PERCENT_SCALE) as f32)
}

impl CompressionReport {
    /// Saving as a percent of the original size, or `None` for an empty
    /// original. Negative when the compressed copy is larger.
    pub fn saving_percent(&self) -> Option<f32> {
        saving_percent_for(self.original_size_bytes, self.compressed_size_bytes)
    }

    /// The locale key the UI renders for this report's mode.
    fn summary_key_for(mode: CompressionMode) -> &'static str {
        match mode {
            CompressionMode::Lossless => "compression.report.lossless",
            CompressionMode::VisuallyLossless => "compression.report.lossy",
            CompressionMode::AlreadyOptimized => "compression.report.already_optimized",
            CompressionMode::Off => "compression.report.off",
        }
    }
}

/// The outcome of one [`compress_bytes`] run, before persistence.
#[derive(Debug)]
pub struct CompressedOutcome {
    /// The compressed bytes, or `None` when the original is kept.
    pub output: Option<Vec<u8>>,
    pub mode: CompressionMode,
    pub quality: Option<u8>,
    pub png_level: Option<u8>,
    pub metadata_stripped: bool,
    pub icc_preserved: bool,
    /// Locale key explaining an Off / AlreadyOptimized outcome, if any.
    pub note_key: Option<&'static str>,
}

impl CompressedOutcome {
    fn kept_as_is(
        mode: CompressionMode,
        quality: Option<u8>,
        png_level: Option<u8>,
        note_key: &'static str,
    ) -> Self {
        Self {
            output: None,
            mode,
            quality,
            png_level,
            metadata_stripped: false,
            icc_preserved: false,
            note_key: Some(note_key),
        }
    }
}

/// Build the stored report for one version from a run outcome.
pub fn build_report(
    file_id: &str,
    version_id: &str,
    settings: &ResolvedPreset,
    original_size_bytes: u64,
    outcome: &CompressedOutcome,
    compressed_blob_hash: Option<String>,
) -> CompressionReport {
    let compressed_size_bytes = outcome
        .output
        .as_ref()
        .map(|bytes| bytes.len() as u64)
        .unwrap_or(original_size_bytes);
    CompressionReport {
        file_id: file_id.to_string(),
        version_id: version_id.to_string(),
        preset: settings.preset.as_str().to_string(),
        quality: outcome.quality,
        png_level: outcome.png_level,
        original_size_bytes,
        compressed_size_bytes,
        compressed_blob_hash,
        mode: outcome.mode,
        metadata_stripped: outcome.metadata_stripped,
        icc_preserved: outcome.icc_preserved,
        summary_key: CompressionReport::summary_key_for(outcome.mode).to_string(),
        details: json!({
            "note_key": outcome.note_key,
            "quality": outcome.quality,
            "png_level": outcome.png_level,
            "saving_percent": saving_percent_for(original_size_bytes, compressed_size_bytes),
        }),
    }
}

/// Whether a compressed copy is worth keeping: strictly smaller, and the
/// saving is at least [`COMPRESSION_MIN_SAVING_PERCENT`] (FR-C9).
fn saving_is_worth_keeping(original_len: usize, compressed_len: usize) -> bool {
    if original_len == 0 || compressed_len >= original_len {
        return false;
    }
    let saving = (original_len - compressed_len) as f64 / original_len as f64 * PERCENT_SCALE;
    saving >= f64::from(COMPRESSION_MIN_SAVING_PERCENT)
}

// ---------------------------------------------------------------------------
// zstd gating (FR-C7, FR-C15)
// ---------------------------------------------------------------------------

/// Whether bytes look like plain text: valid UTF-8 with no control
/// characters other than tab / LF / CR. Used only when no MIME was
/// sniffed — `infer` has no `text/plain` matcher, so plain text
/// otherwise arrives undetected and could never be zstd-compressed.
/// Binary that merely happens to be valid UTF-8 with control bytes
/// in it is not claimed as text. Only the first [`MEDIA_SNIFF_BYTES`]
/// are inspected, matching the classifier's sniff window.
fn looks_like_plain_text(input: &[u8]) -> bool {
    if input.is_empty() {
        return false;
    }
    let sniff_len = input.len().min(MEDIA_SNIFF_BYTES);
    // A multi-byte character split by the sniff boundary is not
    // invalid input: only the complete prefix is judged.
    let text = match std::str::from_utf8(&input[..sniff_len]) {
        Ok(text) => text,
        Err(err) if err.error_len().is_none() => {
            match std::str::from_utf8(&input[..err.valid_up_to()]) {
                Ok(text) => text,
                Err(_) => return false,
            }
        }
        Err(_) => return false,
    };
    !text
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\t' | '\n' | '\r'))
}

/// Decide whether zstd level 3 may be applied to a file, from its
/// detected MIME type (magic-first) and extension. Media, archives and
/// encrypted/opaque types are never compressed; only the allow-lists in
/// the presets data file pass. Unknown types fail closed (not compressed).
pub fn decide_zstd(
    detected_mime: Option<&str>,
    extension: Option<&str>,
    input_len: u64,
) -> AppResult<bool> {
    if input_len < GENERIC_COMPRESS_MIN_BYTES {
        return Ok(false);
    }
    let data = load_presets()?.generic_compression;
    let extension = extension.map(|ext| ext.trim_start_matches('.').to_ascii_lowercase());
    if let Some(mime) = detected_mime {
        let mime = mime.to_ascii_lowercase();
        if mime.starts_with("image/") || mime.starts_with("audio/") || mime.starts_with("video/") {
            return Ok(false);
        }
        if data
            .archive_mime_types
            .iter()
            .any(|archive| archive == &mime)
        {
            return Ok(false);
        }
        // A file wearing an archive/encrypted extension fails closed
        // even when its sniffed MIME is compressible (FR-C7): the name
        // claims a container, so the bytes are not treated as plain
        // text. Only archive extensions veto here — a compressible MIME
        // wins over any other extension, so text wearing a `.pdf` (or
        // `.jpg`) name still compresses; magic wins over the name.
        if let Some(ext) = &extension
            && data.archive_extensions.iter().any(|archive| archive == ext)
        {
            return Ok(false);
        }
        if data
            .compressible_mime_prefixes
            .iter()
            .any(|prefix| mime.starts_with(prefix.as_str()))
        {
            return Ok(true);
        }
        if data
            .compressible_mime_types
            .iter()
            .any(|allowed| allowed == &mime)
        {
            return Ok(true);
        }
        return Ok(false);
    }
    match extension {
        // Extension fallback when no MIME was sniffed: the extension
        // must be on the compressible list, and a skipped extension
        // never passes even if it were ever added to that list.
        Some(ext) => Ok(data
            .compressible_extensions
            .iter()
            .any(|allowed| allowed == &ext)
            && !data.skip_extensions.iter().any(|skip| skip == &ext)),
        None => Ok(false),
    }
}

/// Compress generic bytes with zstd level 3 ([`ZSTD_LEVEL`]).
/// Callers must have passed [`decide_zstd`] first.
pub fn compress_generic(input: &[u8]) -> AppResult<Vec<u8>> {
    Ok(zstd::bulk::compress(input, ZSTD_LEVEL)?)
}

/// Decompress a zstd blob produced by [`compress_generic`], capped at
/// [`MAX_DECODED_BYTES`] so a crafted frame cannot expand without bound.
pub fn decompress_generic(input: &[u8]) -> AppResult<Vec<u8>> {
    use crate::config::MAX_DECODED_BYTES;
    let capacity = usize::try_from(MAX_DECODED_BYTES).unwrap_or(usize::MAX);
    Ok(zstd::bulk::decompress(input, capacity)?)
}

// ---------------------------------------------------------------------------
// JPEG markers: ICC profile + EXIF segment handling (FR-C11)
// ---------------------------------------------------------------------------

/// JPEG marker prefix byte.
const JPEG_MARKER_PREFIX: u8 = 0xFF;
/// JPEG Start Of Image marker.
const JPEG_MARKER_SOI: u8 = 0xD8;
/// JPEG End Of Image marker: parsing stops here.
const JPEG_MARKER_EOI: u8 = 0xD9;
/// JPEG Start Of Scan marker: entropy data follows, parsing stops here.
const JPEG_MARKER_SOS: u8 = 0xDA;
/// JPEG APP2 marker, which carries ICC profile segments.
const JPEG_MARKER_APP2: u8 = 0xE2;
/// JPEG APP1 marker, which carries the EXIF segment.
const JPEG_MARKER_APP1: u8 = 0xE1;
/// Bytes of the segment-length field in a JPEG marker segment.
const JPEG_MARKER_LENGTH_BYTES: usize = 2;
/// Maximum payload bytes of one JPEG marker segment (length field max
/// 65535, minus the 2 length bytes themselves).
const JPEG_MARKER_MAX_PAYLOAD_BYTES: usize = 65533;
/// ICC profile segment identifier (12 bytes, NUL-terminated).
const ICC_PROFILE_IDENTIFIER: &[u8; 12] = b"ICC_PROFILE\0";
/// Bytes of the per-segment ICC header after the identifier: chunk
/// number (1) + chunk count (1).
const ICC_SEGMENT_HEADER_LEN: usize = 14;
/// Maximum ICC profile data bytes per APP2 segment.
const ICC_CHUNK_DATA_LEN: usize = JPEG_MARKER_MAX_PAYLOAD_BYTES - ICC_SEGMENT_HEADER_LEN;
/// EXIF segment identifier (6 bytes, NUL-terminated).
const EXIF_IDENTIFIER: &[u8; 6] = b"Exif\0\0";

/// Scan a JPEG's marker segments, returning `(marker, payload)` pairs in
/// file order. Payloads exclude the 2-byte length field. Stops at SOS /
/// EOI or on malformed data; never panics on untrusted input (FR-C12).
fn jpeg_segments(bytes: &[u8]) -> Vec<(u8, &[u8])> {
    let mut segments = Vec::new();
    if bytes.len() < JPEG_MARKER_LENGTH_BYTES
        || bytes[0] != JPEG_MARKER_PREFIX
        || bytes[1] != JPEG_MARKER_SOI
    {
        return segments;
    }
    let mut pos = JPEG_MARKER_LENGTH_BYTES;
    while pos < bytes.len() {
        if bytes[pos] != JPEG_MARKER_PREFIX {
            break;
        }
        // Skip 0xFF padding bytes between segments.
        while pos < bytes.len() && bytes[pos] == JPEG_MARKER_PREFIX {
            pos += 1;
        }
        if pos >= bytes.len() {
            break;
        }
        let marker = bytes[pos];
        pos += 1;
        if marker == JPEG_MARKER_EOI || marker == JPEG_MARKER_SOS {
            break;
        }
        // Standalone markers (TEM 0x01, RST0–RST7 0xD0–0xD7) carry no
        // length field and no payload.
        if marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            continue;
        }
        if pos + JPEG_MARKER_LENGTH_BYTES > bytes.len() {
            break;
        }
        let length = u16::from_be_bytes([bytes[pos], bytes[pos + 1]]) as usize;
        if length < JPEG_MARKER_LENGTH_BYTES || pos + length > bytes.len() {
            break;
        }
        let payload_start = pos + JPEG_MARKER_LENGTH_BYTES;
        segments.push((marker, &bytes[payload_start..pos + length]));
        pos += length;
    }
    segments
}

/// Extract the ICC profile from a JPEG's APP2 segments, if present.
/// Returns the reassembled profile bytes (chunked segments joined in
/// chunk-number order), or `None` when there is no complete profile.
pub fn extract_icc_profile(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut chunks: Vec<(u8, &[u8])> = Vec::new();
    let mut total: Option<u8> = None;
    for (marker, payload) in jpeg_segments(bytes) {
        if marker != JPEG_MARKER_APP2 || payload.len() < ICC_SEGMENT_HEADER_LEN {
            continue;
        }
        if &payload[..ICC_PROFILE_IDENTIFIER.len()] != ICC_PROFILE_IDENTIFIER {
            continue;
        }
        let chunk_no = payload[ICC_PROFILE_IDENTIFIER.len()];
        let chunk_total = payload[ICC_PROFILE_IDENTIFIER.len() + 1];
        if chunk_no == 0 || chunk_total == 0 {
            return None;
        }
        match total {
            Some(expected) if expected != chunk_total => return None,
            _ => total = Some(chunk_total),
        }
        chunks.push((chunk_no, &payload[ICC_SEGMENT_HEADER_LEN..]));
    }
    let total = total?;
    if chunks.len() != total as usize {
        return None;
    }
    chunks.sort_by_key(|(chunk_no, _)| *chunk_no);
    let mut profile = Vec::new();
    for (_, data) in chunks {
        profile.extend_from_slice(data);
    }
    Some(profile)
}

/// Extract the full EXIF APP1 segment payload (including the
/// `Exif\0\0` identifier), if present, for re-embedding when the user
/// asked to keep metadata.
pub fn extract_exif_app1(bytes: &[u8]) -> Option<Vec<u8>> {
    for (marker, payload) in jpeg_segments(bytes) {
        if marker == JPEG_MARKER_APP1
            && payload.len() >= EXIF_IDENTIFIER.len()
            && &payload[..EXIF_IDENTIFIER.len()] == EXIF_IDENTIFIER
        {
            return Some(payload.to_vec());
        }
    }
    None
}

/// Whether a JPEG carries an EXIF segment at all.
pub fn has_exif(bytes: &[u8]) -> bool {
    extract_exif_app1(bytes).is_some()
}

// ---------------------------------------------------------------------------
// Image decode with decompression-bomb limits (FR-C12)
// ---------------------------------------------------------------------------

/// Map an `image`-crate error to [`AppError::Internal`], logging the
/// cause server-side. The error text never reaches the client (NFR-S6).
fn map_image_error(err: image::ImageError) -> AppError {
    tracing::error!(error = %err, "image decode/encode failed");
    AppError::Internal
}

/// Check decoded-image limits before decoding (FR-C12).
pub fn check_image_limits(width: u32, height: u32) -> AppResult<()> {
    use crate::config::{IMAGE_BYTES_PER_PIXEL_RGBA, MAX_DECODED_BYTES, MAX_IMAGE_PIXELS};
    let pixels = u64::from(width) * u64::from(height);
    if pixels > MAX_IMAGE_PIXELS {
        return Err(AppError::PayloadTooLarge);
    }
    if pixels * IMAGE_BYTES_PER_PIXEL_RGBA > MAX_DECODED_BYTES {
        return Err(AppError::PayloadTooLarge);
    }
    Ok(())
}

/// Decode image bytes after enforcing the pixel/byte limits from the
/// header only (never decode first and check later).
fn decode_image_checked(bytes: &[u8]) -> AppResult<image::DynamicImage> {
    // `with_guessed_format` returns `io::Result` (not `ImageResult`),
    // so its error converts through `From<std::io::Error>` instead of
    // the image-error mapper.
    let reader = image::ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    let (width, height) = reader.into_dimensions().map_err(map_image_error)?;
    check_image_limits(width, height)?;
    image::load_from_memory(bytes).map_err(map_image_error)
}

// ---------------------------------------------------------------------------
// Encoders
// ---------------------------------------------------------------------------

/// Luma chroma-subsampling factors for 4:2:0 JPEG output (FR-C2):
/// luma full resolution, chroma half in each dimension.
const JPEG_LUMA_SUBSAMPLE: i32 = 2;
/// Chroma subsampling factor for 4:2:0 JPEG output (FR-C2).
const JPEG_CHROMA_SUBSAMPLE: i32 = 1;

/// Encode RGB pixels to JPEG with mozjpeg: progressive scans, trellis
/// scan optimisation, 4:2:0 subsampling. ICC profile and (when asked)
/// the EXIF segment are re-embedded as markers. Runs on a blocking
/// thread via the caller (`jobs::run_blocking`, FR-C8).
#[allow(clippy::too_many_arguments)]
fn encode_jpeg_mozjpeg(
    rgb: &[u8],
    width: u32,
    height: u32,
    quality: u8,
    icc_profile: Option<&[u8]>,
    exif_app1: Option<&[u8]>,
) -> AppResult<Vec<u8>> {
    use mozjpeg::{ColorSpace, Compress, Marker};
    let mut encoder = Compress::new(ColorSpace::JCS_RGB);
    encoder.set_size(width as usize, height as usize);
    encoder.set_quality(f32::from(quality));
    encoder.set_progressive_mode();
    encoder.set_optimize_scans(true);
    for (index, component) in encoder.components_mut().iter_mut().enumerate() {
        let factor = if index == 0 {
            JPEG_LUMA_SUBSAMPLE
        } else {
            JPEG_CHROMA_SUBSAMPLE
        };
        component.h_samp_factor = factor;
        component.v_samp_factor = factor;
    }
    // mozjpeg 0.10 takes the output writer in `start_compress`
    // (there is no `set_mem_dest` / `data_to_vec` any more); markers
    // and scanlines live on the started compressor, and `finish`
    // returns the writer holding the encoded bytes.
    let mut started = encoder.start_compress(Vec::new())?;
    if let Some(exif) = exif_app1 {
        started.write_marker(Marker::APP(1), exif);
    }
    if let Some(profile) = icc_profile {
        // ICC profiles are re-embedded as APP2 segments with 1-based
        // chunk numbers, matching what this codebase's extractor
        // expects (see `extract_icc_profile`).
        let total_chunks = profile
            .chunks(ICC_CHUNK_DATA_LEN)
            .count()
            .min(u8::MAX as usize);
        for (index, chunk) in profile.chunks(ICC_CHUNK_DATA_LEN).enumerate() {
            if index >= total_chunks {
                break;
            }
            let mut segment = Vec::with_capacity(ICC_SEGMENT_HEADER_LEN + chunk.len());
            segment.extend_from_slice(ICC_PROFILE_IDENTIFIER);
            segment.push((index + 1) as u8);
            segment.push(total_chunks as u8);
            segment.extend_from_slice(chunk);
            started.write_marker(Marker::APP(2), &segment);
        }
    }
    started.write_scanlines(rgb)?;
    let output = started.finish()?;
    Ok(output)
}

/// Lossless-only JPEG (FR-C3): keep the file byte-identical.
///
/// The pinned `mozjpeg` crate exposes no DCT-coefficient API, so a
/// jpegtran-style coefficient-preserving re-encode cannot be expressed
/// through it, and any pixel re-encode would break the zero-pixel-change
/// guarantee. Returning the input unchanged is the only honest
/// implementation available in the MVP; the report says so (note key
/// `compression.note.jpeg_lossless_passthrough`).
pub fn encode_jpeg_lossless(bytes: &[u8]) -> AppResult<Vec<u8>> {
    Ok(bytes.to_vec())
}

/// Lossy JPEG encode at one quality setting (Balanced / Maximum).
/// Returns the encoded bytes, whether EXIF/GPS was stripped, and
/// whether an ICC profile was preserved.
fn encode_jpeg_lossy(
    bytes: &[u8],
    quality: u8,
    strip_metadata: bool,
) -> AppResult<(Vec<u8>, bool, bool)> {
    let icc_profile = extract_icc_profile(bytes);
    let had_exif = has_exif(bytes);
    let exif_app1 = if strip_metadata {
        None
    } else {
        extract_exif_app1(bytes)
    };
    let image = decode_image_checked(bytes)?;
    let width = image.width();
    let height = image.height();
    let rgb = image.to_rgb8();
    let output = encode_jpeg_mozjpeg(
        rgb.as_raw(),
        width,
        height,
        quality,
        icc_profile.as_deref(),
        exif_app1.as_deref(),
    )?;
    Ok((output, strip_metadata && had_exif, icc_profile.is_some()))
}

/// Lossless PNG optimisation with oxipng (FR-C2/FR-C4). Never uses
/// `--alpha` / `--scale16` (technically lossy); the strip mode is
/// `Safe` when metadata is stripped (keeps the ICC profile) and
/// `None` when metadata is kept.
fn encode_png(bytes: &[u8], level: u8, strip_metadata: bool) -> AppResult<Vec<u8>> {
    let mut options = oxipng::Options::from_preset(level);
    options.strip = if strip_metadata {
        oxipng::StripChunks::Safe
    } else {
        oxipng::StripChunks::None
    };
    options.scale_16 = false;
    options.optimize_alpha = false;
    oxipng::optimize_from_memory(bytes, &options).map_err(|err| {
        tracing::error!(error = %err, "oxipng optimisation failed");
        AppError::Internal
    })
}

/// Target format for an explicit image encode request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetImageFormat {
    Jpeg,
    Png,
    Webp,
    Avif,
}

impl TargetImageFormat {
    /// Map a detected MIME type to an encode target, if it is an image.
    pub fn from_mime(mime: &str) -> Option<Self> {
        match mime {
            "image/jpeg" => Some(Self::Jpeg),
            "image/png" => Some(Self::Png),
            "image/webp" => Some(Self::Webp),
            "image/avif" => Some(Self::Avif),
            _ => None,
        }
    }
}

/// Lossy WebP encoding is UNSUPPORTED in this codebase (FR-C13).
///
/// The `image` crate's default WebP encoder is lossless-only and
/// silently ignores the quality parameter, so routing a lossy WebP
/// request through it would produce a lossless file labelled with a
/// quality setting. This function always fails closed; if lossy WebP is
/// ever needed, use the `webp` crate (libwebp bindings) with a test
/// asserting the lossy output chunk type (VP8 vs VP8L).
pub fn encode_webp_lossy(_bytes: &[u8], _quality: u8) -> AppResult<CompressedOutcome> {
    Err(AppError::validation_failed(
        "compression.webp_lossy_unsupported",
    ))
}

/// Explicit image encode entry point. JPEG and PNG follow the resolved
/// preset; WebP/AVIF have no supported encoder in the MVP and fail
/// closed (FR-C13, FR-C14: no format transcoding by default).
pub fn encode_image(
    bytes: &[u8],
    format: TargetImageFormat,
    settings: &ResolvedPreset,
) -> AppResult<CompressedOutcome> {
    match format {
        TargetImageFormat::Jpeg => match settings.preset {
            CompressionPreset::Lossless => {
                // Byte-identical passthrough (see `encode_jpeg_lossless`):
                // no output bytes are produced; the report records the
                // original as the compressed copy.
                Ok(CompressedOutcome::kept_as_is(
                    CompressionMode::Lossless,
                    None,
                    None,
                    "compression.note.jpeg_lossless_passthrough",
                ))
            }
            CompressionPreset::Off => Ok(CompressedOutcome::kept_as_is(
                CompressionMode::Off,
                None,
                None,
                "compression.note.preset_off",
            )),
            CompressionPreset::Balanced | CompressionPreset::Maximum => {
                let (output, metadata_stripped, icc_preserved) =
                    encode_jpeg_lossy(bytes, settings.jpeg_quality, settings.strip_metadata)?;
                if saving_is_worth_keeping(bytes.len(), output.len()) {
                    Ok(CompressedOutcome {
                        output: Some(output),
                        mode: CompressionMode::VisuallyLossless,
                        quality: Some(settings.jpeg_quality),
                        png_level: None,
                        metadata_stripped,
                        icc_preserved,
                        note_key: None,
                    })
                } else {
                    Ok(CompressedOutcome::kept_as_is(
                        CompressionMode::AlreadyOptimized,
                        Some(settings.jpeg_quality),
                        None,
                        "compression.note.already_optimized",
                    ))
                }
            }
        },
        TargetImageFormat::Png => match settings.preset {
            CompressionPreset::Off => Ok(CompressedOutcome::kept_as_is(
                CompressionMode::Off,
                None,
                None,
                "compression.note.preset_off",
            )),
            _ => {
                let output = encode_png(bytes, settings.png_level, settings.strip_metadata)?;
                if saving_is_worth_keeping(bytes.len(), output.len()) {
                    Ok(CompressedOutcome {
                        output: Some(output),
                        mode: CompressionMode::Lossless,
                        quality: None,
                        png_level: Some(settings.png_level),
                        metadata_stripped: settings.strip_metadata,
                        icc_preserved: true,
                        note_key: None,
                    })
                } else {
                    Ok(CompressedOutcome::kept_as_is(
                        CompressionMode::AlreadyOptimized,
                        None,
                        Some(settings.png_level),
                        "compression.note.already_optimized",
                    ))
                }
            }
        },
        TargetImageFormat::Webp | TargetImageFormat::Avif => {
            encode_webp_lossy(bytes, settings.jpeg_quality)
        }
    }
}

/// The upload-pipeline entry point (FR-C1–C15): compress one file's
/// bytes under the resolved preset, given its detected MIME type and its
/// filename extension (for the zstd gate's extension fallback).
/// WebP/AVIF uploads are stored as-is (FR-C2); non-image files go
/// through the zstd gate (FR-C7); anything else is kept as-is with a
/// note key explaining why. Plain text with no sniffed MIME is treated
/// as `text/plain` (see [`looks_like_plain_text`]) — `infer` has no
/// text matcher, so without this no text file could ever compress.
/// Never re-encodes an already-compressed upload more than once per
/// version: the caller (job handler) runs this at most once per
/// version and skips versions that already have a report (FR-C10).
pub fn compress_bytes(
    input: &[u8],
    detected_mime: Option<&str>,
    extension: Option<&str>,
    settings: &ResolvedPreset,
) -> AppResult<CompressedOutcome> {
    if settings.preset == CompressionPreset::Off {
        return Ok(CompressedOutcome::kept_as_is(
            CompressionMode::Off,
            None,
            None,
            "compression.note.preset_off",
        ));
    }
    // No sniffed MIME: plain text is the one type `infer` cannot
    // recognise, so sniff the content itself. The sniff lives here,
    // not in `media::detect`: upload-time classification deliberately
    // leaves `detected_mime` NULL for text (downloads fall back to
    // `application/octet-stream` until Stream 4 classifies), so the
    // classifier must not claim text — but the compressor still has
    // to recognise it, or the zstd path is dead for every text file.
    let detected_mime = match detected_mime {
        Some(mime) => Some(mime),
        None if looks_like_plain_text(input) => Some("text/plain"),
        None => None,
    };
    let Some(mime) = detected_mime else {
        return Ok(CompressedOutcome::kept_as_is(
            CompressionMode::Off,
            None,
            None,
            "compression.note.unknown_type",
        ));
    };
    if let Some(format) = TargetImageFormat::from_mime(mime) {
        return match format {
            TargetImageFormat::Webp | TargetImageFormat::Avif => Ok(CompressedOutcome::kept_as_is(
                CompressionMode::Off,
                None,
                None,
                "compression.note.format_stored_as_is",
            )),
            _ => encode_image(input, format, settings),
        };
    }
    if mime.starts_with("image/") {
        return Ok(CompressedOutcome::kept_as_is(
            CompressionMode::Off,
            None,
            None,
            "compression.note.format_not_supported",
        ));
    }
    let extension = extension.map(|ext| ext.trim_start_matches('.').to_ascii_lowercase());
    if !decide_zstd(Some(mime), extension.as_deref(), input.len() as u64)? {
        return Ok(CompressedOutcome::kept_as_is(
            CompressionMode::Off,
            None,
            None,
            "compression.note.type_not_compressible",
        ));
    }
    let output = compress_generic(input)?;
    if saving_is_worth_keeping(input.len(), output.len()) {
        Ok(CompressedOutcome {
            output: Some(output),
            mode: CompressionMode::Lossless,
            quality: None,
            png_level: None,
            metadata_stripped: false,
            icc_preserved: false,
            note_key: None,
        })
    } else {
        Ok(CompressedOutcome::kept_as_is(
            CompressionMode::AlreadyOptimized,
            None,
            None,
            "compression.note.already_optimized",
        ))
    }
}

// ---------------------------------------------------------------------------
// Persistence: compression_reports
// ---------------------------------------------------------------------------

#[derive(Debug, sqlx::FromRow)]
struct CompressionReportRow {
    file_id: String,
    version_id: String,
    preset: String,
    quality: Option<i64>,
    png_level: Option<i64>,
    original_size_bytes: i64,
    compressed_size_bytes: i64,
    compressed_blob_hash: Option<String>,
    mode: String,
    metadata_stripped: i64,
    icc_preserved: i64,
    summary_key: String,
    details: String,
}

impl CompressionReportRow {
    fn into_report(self) -> AppResult<CompressionReport> {
        let details: Value = serde_json::from_str(&self.details)?;
        Ok(CompressionReport {
            file_id: self.file_id,
            version_id: self.version_id,
            preset: self.preset,
            quality: self.quality.map(|value| value as u8),
            png_level: self.png_level.map(|value| value as u8),
            original_size_bytes: u64::try_from(self.original_size_bytes).unwrap_or(0),
            compressed_size_bytes: u64::try_from(self.compressed_size_bytes).unwrap_or(0),
            compressed_blob_hash: self.compressed_blob_hash,
            mode: CompressionMode::from_db_value(&self.mode)?,
            metadata_stripped: self.metadata_stripped != 0,
            icc_preserved: self.icc_preserved != 0,
            summary_key: self.summary_key,
            details,
        })
    }
}

const REPORT_COLUMNS: &str = "file_id, version_id, preset, quality, png_level, \
    original_size_bytes, compressed_size_bytes, compressed_blob_hash, mode, \
    metadata_stripped, icc_preserved, summary_key, details";

/// Fetch the latest compression report for a file, if any.
pub async fn find_report(pool: &SqlitePool, file_id: &str) -> AppResult<Option<CompressionReport>> {
    // Built with `QueryBuilder` (not `format!`): the column list is a
    // static fragment and the value is a bound parameter, so no
    // string-concatenated SQL ever reaches the driver.
    let mut builder = sqlx::QueryBuilder::new("SELECT ");
    builder.push(REPORT_COLUMNS);
    builder.push(" FROM compression_reports WHERE file_id = ");
    builder.push_bind(file_id);
    builder.push(" ORDER BY created_at DESC, version_id DESC LIMIT 1");
    let row: Option<CompressionReportRow> = builder.build_query_as().fetch_optional(pool).await?;
    row.map(CompressionReportRow::into_report).transpose()
}

/// Fetch the report for one exact file version, if any.
pub async fn find_report_for_version(
    pool: &SqlitePool,
    file_id: &str,
    version_id: &str,
) -> AppResult<Option<CompressionReport>> {
    let mut builder = sqlx::QueryBuilder::new("SELECT ");
    builder.push(REPORT_COLUMNS);
    builder.push(" FROM compression_reports WHERE file_id = ");
    builder.push_bind(file_id);
    builder.push(" AND version_id = ");
    builder.push_bind(version_id);
    let row: Option<CompressionReportRow> = builder.build_query_as().fetch_optional(pool).await?;
    row.map(CompressionReportRow::into_report).transpose()
}

/// Store (or replace, on re-run) a report inside the caller's
/// transaction, so it commits atomically with the audit event (FR-L2).
/// `owner_id` is the file owner's id: the report's derived-blob
/// reference is the composite foreign key (owner_id,
/// compressed_blob_hash) to `blobs` (migration 0023), so the owner
/// must be stored with the report or the reference points nowhere.
pub async fn store_report_tx(
    tx: &mut Transaction<'_, Sqlite>,
    owner_id: &str,
    report: &CompressionReport,
) -> AppResult<()> {
    let now_ms = now_epoch_ms();
    let details_json = serde_json::to_string(&report.details)?;
    sqlx::query(
        "INSERT INTO compression_reports \
         (file_id, version_id, preset, quality, png_level, \
          original_size_bytes, compressed_size_bytes, owner_id, compressed_blob_hash, \
          mode, metadata_stripped, icc_preserved, summary_key, details, \
          created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
         ON CONFLICT(file_id, version_id) DO UPDATE SET \
          preset = excluded.preset, quality = excluded.quality, \
          png_level = excluded.png_level, \
          original_size_bytes = excluded.original_size_bytes, \
          compressed_size_bytes = excluded.compressed_size_bytes, \
          owner_id = excluded.owner_id, \
          compressed_blob_hash = excluded.compressed_blob_hash, \
          mode = excluded.mode, \
          metadata_stripped = excluded.metadata_stripped, \
          icc_preserved = excluded.icc_preserved, \
          summary_key = excluded.summary_key, details = excluded.details, \
          updated_at = excluded.updated_at",
    )
    .bind(&report.file_id)
    .bind(&report.version_id)
    .bind(&report.preset)
    .bind(report.quality.map(i64::from))
    .bind(report.png_level.map(i64::from))
    .bind(i64::try_from(report.original_size_bytes).unwrap_or(i64::MAX))
    .bind(i64::try_from(report.compressed_size_bytes).unwrap_or(i64::MAX))
    .bind(owner_id)
    .bind(&report.compressed_blob_hash)
    .bind(report.mode.as_str())
    .bind(i64::from(report.metadata_stripped))
    .bind(i64::from(report.icc_preserved))
    .bind(&report.summary_key)
    .bind(details_json)
    .bind(now_ms)
    .bind(now_ms)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Store a report in its own transaction (no audit event attached).
pub async fn store_report(
    pool: &SqlitePool,
    owner_id: &str,
    report: &CompressionReport,
) -> AppResult<()> {
    let mut tx = pool.begin().await?;
    store_report_tx(&mut tx, owner_id, report).await?;
    tx.commit().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{JPEG_QUALITY_MAXIMUM_MIN, PNG_OPTIMIZATION_MAXIMUM};

    /// Test-only image width in pixels.
    const TEST_IMAGE_WIDTH: u32 = 32;
    /// Test-only image height in pixels.
    const TEST_IMAGE_HEIGHT: u32 = 24;
    /// Test-only JPEG quality for fixture generation (inside 60–95).
    const TEST_JPEG_QUALITY: u8 = 90;
    /// Test-only original size for saving-percent math.
    const TEST_ORIGINAL_SIZE: u64 = 1000;
    /// Test-only compressed size for saving-percent math (20% saving).
    const TEST_COMPRESSED_SIZE: u64 = 800;
    /// Test-only expected saving percent for the sizes above.
    const TEST_SAVING_PERCENT: f32 = 20.0;
    /// JPEG Start Of Image marker bytes.
    const JPEG_SOI: [u8; 2] = [0xFF, 0xD8];
    /// PNG signature bytes.
    const PNG_SIGNATURE: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];

    /// Deterministic RGB gradient pixels (no fixture files needed).
    fn test_rgb_pixels(width: u32, height: u32) -> Vec<u8> {
        let mut pixels = Vec::with_capacity((width * height * 3) as usize);
        for y in 0..height {
            for x in 0..width {
                pixels.push((x * 255 / width.max(1)) as u8);
                pixels.push((y * 255 / height.max(1)) as u8);
                pixels.push(((x + y) * 255 / (width + height).max(1)) as u8);
            }
        }
        pixels
    }

    /// A small JPEG fixture, encoded with the `image` crate.
    fn test_jpeg_bytes() -> Vec<u8> {
        let pixels = test_rgb_pixels(TEST_IMAGE_WIDTH, TEST_IMAGE_HEIGHT);
        let image = image::RgbImage::from_raw(TEST_IMAGE_WIDTH, TEST_IMAGE_HEIGHT, pixels)
            .expect("fixture pixels must form an image");
        let dynamic = image::DynamicImage::ImageRgb8(image);
        let mut buf = Cursor::new(Vec::new());
        dynamic
            .write_to(&mut buf, image::ImageFormat::Jpeg)
            .expect("fixture JPEG must encode");
        buf.into_inner()
    }

    /// A small PNG fixture, encoded with the `image` crate.
    fn test_png_bytes() -> Vec<u8> {
        let pixels = test_rgb_pixels(TEST_IMAGE_WIDTH, TEST_IMAGE_HEIGHT);
        let image = image::RgbImage::from_raw(TEST_IMAGE_WIDTH, TEST_IMAGE_HEIGHT, pixels)
            .expect("fixture pixels must form an image");
        let dynamic = image::DynamicImage::ImageRgb8(image);
        let mut buf = Cursor::new(Vec::new());
        dynamic
            .write_to(&mut buf, image::ImageFormat::Png)
            .expect("fixture PNG must encode");
        buf.into_inner()
    }

    fn balanced_settings() -> ResolvedPreset {
        resolve_preset("balanced", None).expect("balanced must resolve")
    }

    fn maximum_settings() -> ResolvedPreset {
        resolve_preset("maximum", None).expect("maximum must resolve")
    }

    #[test]
    fn presets_resolve_to_the_documented_values() {
        let balanced = balanced_settings();
        assert_eq!(balanced.preset, CompressionPreset::Balanced);
        assert_eq!(balanced.jpeg_quality, JPEG_QUALITY_DEFAULT);
        assert_eq!(balanced.png_level, PNG_OPTIMIZATION_DEFAULT);
        assert!(balanced.strip_metadata);
        assert!(balanced.keep_original);

        let maximum = maximum_settings();
        assert_eq!(maximum.jpeg_quality, JPEG_QUALITY_MAXIMUM_MIN);
        assert_eq!(maximum.png_level, PNG_OPTIMIZATION_MAXIMUM);

        let off = resolve_preset("off", None).expect("off must resolve");
        assert_eq!(off.preset, CompressionPreset::Off);
        assert!(!off.strip_metadata);

        let lossless = resolve_preset("lossless", None).expect("lossless must resolve");
        assert_eq!(lossless.preset, CompressionPreset::Lossless);
        assert!(lossless.strip_metadata);

        assert!(resolve_preset("turbo", None).is_err());
        assert_eq!(
            CompressionPreset::from_db_value("balanced").expect("parse"),
            CompressionPreset::Balanced
        );
        assert_eq!(CompressionPreset::Balanced.as_str(), "balanced");
    }

    #[test]
    fn per_format_overrides_are_clamped_to_the_documented_ranges() {
        let settings = resolve_preset(
            "balanced",
            Some(r#"{"compression": {"jpeg_quality": 99, "png_level": 99}}"#),
        )
        .expect("overrides must resolve");
        assert_eq!(settings.jpeg_quality, JPEG_QUALITY_MAX);
        assert_eq!(settings.png_level, PNG_OPTIMIZATION_MAX);

        let settings = resolve_preset(
            "balanced",
            Some(r#"{"jpeg_quality": 10, "png_level": 0, "strip_metadata": false}"#),
        )
        .expect("top-level overrides must resolve");
        assert_eq!(settings.jpeg_quality, JPEG_QUALITY_MIN);
        assert_eq!(settings.png_level, PNG_OPTIMIZATION_MIN);
        assert!(!settings.strip_metadata);

        let settings =
            parse_user_settings(Some("not json")).expect_err("malformed settings must fail");
        let _ = settings;
    }

    #[test]
    fn saving_percent_math_is_honest() {
        let report = build_report(
            "file-1",
            "version-1",
            &balanced_settings(),
            TEST_ORIGINAL_SIZE,
            &CompressedOutcome {
                output: Some(vec![0u8; TEST_COMPRESSED_SIZE as usize]),
                mode: CompressionMode::VisuallyLossless,
                quality: Some(JPEG_QUALITY_DEFAULT),
                png_level: None,
                metadata_stripped: true,
                icc_preserved: false,
                note_key: None,
            },
            None,
        );
        assert_eq!(report.saving_percent(), Some(TEST_SAVING_PERCENT));
        assert_eq!(report.compressed_size_bytes, TEST_COMPRESSED_SIZE);
        assert_eq!(report.summary_key, "compression.report.lossy");
        assert_eq!(
            report.details["quality"],
            serde_json::json!(JPEG_QUALITY_DEFAULT)
        );

        let empty = build_report(
            "file-1",
            "version-1",
            &balanced_settings(),
            0,
            &CompressedOutcome::kept_as_is(
                CompressionMode::Off,
                None,
                None,
                "compression.note.preset_off",
            ),
            None,
        );
        assert_eq!(empty.saving_percent(), None);
        assert_eq!(empty.summary_key, "compression.report.off");
    }

    #[test]
    fn zstd_gate_allows_text_and_blocks_media_archives_and_encrypted() {
        // Compressible types pass.
        assert!(decide_zstd(Some("text/plain"), Some("txt"), 2048).expect("gate"));
        assert!(decide_zstd(Some("application/json"), Some("json"), 2048).expect("gate"));
        assert!(decide_zstd(Some("text/csv"), Some("csv"), 2048).expect("gate"));
        assert!(decide_zstd(Some("application/msword"), Some("doc"), 2048).expect("gate"));
        // Unknown magic + a compressible extension passes (extension fallback).
        assert!(decide_zstd(None, Some("txt"), 2048).expect("gate"));
        // Media, archives and opaque types never pass.
        assert!(!decide_zstd(Some("image/jpeg"), Some("jpg"), 2048).expect("gate"));
        assert!(!decide_zstd(Some("audio/mpeg"), Some("mp3"), 2048).expect("gate"));
        assert!(!decide_zstd(Some("video/mp4"), Some("mp4"), 2048).expect("gate"));
        assert!(!decide_zstd(Some("application/zip"), Some("zip"), 2048).expect("gate"));
        assert!(!decide_zstd(Some("application/gzip"), Some("gz"), 2048).expect("gate"));
        assert!(!decide_zstd(Some("application/zstd"), Some("zst"), 2048).expect("gate"));
        assert!(!decide_zstd(Some("application/octet-stream"), Some("bin"), 2048).expect("gate"));
        assert!(!decide_zstd(Some("application/pdf"), Some("pdf"), 2048).expect("gate"));
        // A text file wearing an archive extension fails closed.
        assert!(!decide_zstd(Some("text/plain"), Some("zip"), 2048).expect("gate"));
        // …but text wearing a non-archive extension still compresses:
        // the sniffed MIME wins over the name (a `.pdf` that is really
        // text is text, and only archive extensions veto a
        // compressible MIME).
        assert!(decide_zstd(Some("text/plain"), Some("pdf"), 2048).expect("gate"));
        assert!(decide_zstd(Some("text/plain"), Some("jpg"), 2048).expect("gate"));
        // Tiny inputs are never worth a zstd frame.
        assert!(
            !decide_zstd(
                Some("text/plain"),
                Some("txt"),
                GENERIC_COMPRESS_MIN_BYTES - 1
            )
            .expect("gate")
        );
        // No mime and no extension fails closed.
        assert!(!decide_zstd(None, None, 2048).expect("gate"));
    }

    #[test]
    fn zstd_round_trips_losslessly() {
        let input = b"open-drive compresses text losslessly, \
            and the same sentence repeats "
            .repeat(64);
        let compressed = compress_generic(&input).expect("zstd compress");
        assert!(compressed.len() < input.len());
        let restored = decompress_generic(&compressed).expect("zstd decompress");
        assert_eq!(restored, input);
    }

    #[test]
    fn text_with_no_sniffed_mime_is_still_compressed() {
        // `infer` has no `text/plain` matcher, so plain text arrives
        // with no detected MIME — even wearing a `.pdf` name, the
        // content sniff must recognise it and zstd must compress it.
        let text = "The quick brown fox jumps over the lazy dog.\n".repeat(64);
        let outcome = compress_bytes(text.as_bytes(), None, Some("pdf"), &balanced_settings())
            .expect("text compress");
        assert_eq!(outcome.mode, CompressionMode::Lossless);
        let output = outcome.output.expect("zstd output");
        assert_eq!(
            decompress_generic(&output).expect("zstd round-trip"),
            text.as_bytes()
        );

        // Binary with no sniffed MIME still fails closed as unknown.
        let binary = vec![0xFF, 0xFE, 0x00, 0x41, 0x89, 0x50, 0x4E, 0x47];
        let outcome = compress_bytes(&binary, None, Some("bin"), &balanced_settings())
            .expect("binary compress");
        assert_eq!(outcome.mode, CompressionMode::Off);
        assert!(outcome.output.is_none());
        assert_eq!(outcome.note_key, Some("compression.note.unknown_type"));
    }

    #[test]
    fn balanced_jpeg_re_encode_is_valid_and_reports_its_quality() {
        let jpeg = test_jpeg_bytes();
        let outcome = compress_bytes(&jpeg, Some("image/jpeg"), Some("jpg"), &balanced_settings())
            .expect("jpeg compress");
        // Either the re-encode saved enough to keep, or the file was
        // already optimal; both are honest outcomes for a tiny fixture.
        assert!(matches!(
            outcome.mode,
            CompressionMode::VisuallyLossless | CompressionMode::AlreadyOptimized
        ));
        if let Some(output) = &outcome.output {
            assert_eq!(output[..JPEG_SOI.len()], JPEG_SOI);
            assert_eq!(outcome.quality, Some(JPEG_QUALITY_DEFAULT));
            decode_image_checked(output).expect("re-encoded JPEG must decode");
        } else {
            assert_eq!(outcome.mode, CompressionMode::AlreadyOptimized);
        }
    }

    #[test]
    fn maximum_jpeg_uses_the_low_end_of_the_documented_range() {
        let jpeg = test_jpeg_bytes();
        let outcome = compress_bytes(&jpeg, Some("image/jpeg"), Some("jpg"), &maximum_settings())
            .expect("jpeg compress");
        if outcome.output.is_some() {
            assert_eq!(outcome.quality, Some(JPEG_QUALITY_MAXIMUM_MIN));
        }
    }

    #[test]
    fn lossless_jpeg_keeps_the_file_byte_identical() {
        let jpeg = test_jpeg_bytes();
        let settings = resolve_preset("lossless", None).expect("lossless must resolve");
        let outcome = compress_bytes(&jpeg, Some("image/jpeg"), Some("jpg"), &settings)
            .expect("lossless jpeg");
        assert_eq!(outcome.mode, CompressionMode::Lossless);
        assert!(outcome.output.is_none());
        let report = build_report(
            "file-1",
            "version-1",
            &settings,
            jpeg.len() as u64,
            &outcome,
            None,
        );
        assert_eq!(report.compressed_size_bytes, jpeg.len() as u64);
        assert_eq!(report.saving_percent(), Some(0.0));
        assert_eq!(
            report.details["note_key"],
            serde_json::json!("compression.note.jpeg_lossless_passthrough")
        );
        // The passthrough helper itself is byte-identical.
        assert_eq!(encode_jpeg_lossless(&jpeg).expect("passthrough"), jpeg);
    }

    #[test]
    fn png_optimisation_is_lossless_and_never_grows_the_file() {
        let png = test_png_bytes();
        let outcome = compress_bytes(&png, Some("image/png"), Some("png"), &balanced_settings())
            .expect("png compress");
        assert!(matches!(
            outcome.mode,
            CompressionMode::Lossless | CompressionMode::AlreadyOptimized
        ));
        if let Some(output) = &outcome.output {
            assert_eq!(output[..PNG_SIGNATURE.len()], PNG_SIGNATURE);
            assert!(output.len() <= png.len());
            assert_eq!(outcome.png_level, Some(PNG_OPTIMIZATION_DEFAULT));
        }
    }

    #[test]
    fn off_preset_stores_byte_for_byte() {
        let jpeg = test_jpeg_bytes();
        let settings = resolve_preset("off", None).expect("off must resolve");
        let outcome = compress_bytes(&jpeg, Some("image/jpeg"), Some("jpg"), &settings)
            .expect("off compress");
        assert_eq!(outcome.mode, CompressionMode::Off);
        assert!(outcome.output.is_none());
    }

    #[test]
    fn webp_and_avif_uploads_are_stored_as_is() {
        let bytes = vec![0u8; 2048];
        let outcome = compress_bytes(
            &bytes,
            Some("image/webp"),
            Some("webp"),
            &balanced_settings(),
        )
        .expect("webp stored as-is");
        assert_eq!(outcome.mode, CompressionMode::Off);
        assert!(outcome.output.is_none());
        let outcome = compress_bytes(
            &bytes,
            Some("image/avif"),
            Some("avif"),
            &balanced_settings(),
        )
        .expect("avif stored as-is");
        assert_eq!(outcome.mode, CompressionMode::Off);
    }

    /// NEGATIVE TEST (FR-C13, doc 02 §7): lossy WebP via the `image`
    /// crate's default encoder MUST NOT be used — it is lossless-only
    /// and silently ignores quality. The encode entry point therefore
    /// rejects every lossy-WebP request, and this codebase contains no
    /// call to the `image` crate's WebP encoder at all (verify with a
    /// grep for `WebPEncoder`: only this test and the doc comments
    /// above may mention it).
    #[test]
    fn lossy_webp_encoding_is_rejected() {
        let bytes = test_jpeg_bytes();
        let err = encode_webp_lossy(&bytes, TEST_JPEG_QUALITY).expect_err("must reject");
        assert_eq!(err.code(), "validation_failed");
        assert_eq!(err.message_key(), "compression.webp_lossy_unsupported");

        let settings = balanced_settings();
        let err = encode_image(&bytes, TargetImageFormat::Webp, &settings)
            .expect_err("webp encode entry point must reject");
        assert_eq!(err.message_key(), "compression.webp_lossy_unsupported");
        let err = encode_image(&bytes, TargetImageFormat::Avif, &settings)
            .expect_err("avif encode entry point must reject");
        assert_eq!(err.message_key(), "compression.webp_lossy_unsupported");
    }

    #[test]
    fn jpeg_segments_find_icc_and_exif_markers() {
        // Synthetic JPEG: SOI + APP2 ICC segment + APP1 EXIF segment + EOI.
        let mut bytes = vec![0xFF, 0xD8];
        let icc_data = [0xAAu8, 0xBB, 0xCC];
        let mut icc_payload = Vec::new();
        icc_payload.extend_from_slice(ICC_PROFILE_IDENTIFIER);
        icc_payload.push(1);
        icc_payload.push(1);
        icc_payload.extend_from_slice(&icc_data);
        let icc_len = (icc_payload.len() + JPEG_MARKER_LENGTH_BYTES) as u16;
        bytes.extend_from_slice(&[0xFF, JPEG_MARKER_APP2]);
        bytes.extend_from_slice(&icc_len.to_be_bytes());
        bytes.extend_from_slice(&icc_payload);
        let exif_payload = [b'E', b'x', b'i', b'f', 0, 0, 0x49, 0x49];
        let exif_len = (exif_payload.len() + JPEG_MARKER_LENGTH_BYTES) as u16;
        bytes.extend_from_slice(&[0xFF, JPEG_MARKER_APP1]);
        bytes.extend_from_slice(&exif_len.to_be_bytes());
        bytes.extend_from_slice(&exif_payload);
        bytes.extend_from_slice(&[0xFF, 0xD9]);

        assert_eq!(extract_icc_profile(&bytes).expect("icc"), icc_data);
        assert!(has_exif(&bytes));
        let exif = extract_exif_app1(&bytes).expect("exif");
        assert_eq!(exif, exif_payload);
        assert!(!has_exif(&test_png_bytes()));
        assert_eq!(extract_icc_profile(&test_png_bytes()), None);
    }

    #[test]
    fn decode_limits_reject_huge_dimensions_before_decoding() {
        assert!(check_image_limits(100, 100).is_ok());
        assert!(check_image_limits(u32::MAX, u32::MAX).is_err());
    }

    #[test]
    fn modes_round_trip_through_their_stored_strings() {
        for (value, mode) in [
            ("lossless", CompressionMode::Lossless),
            ("visually_lossless", CompressionMode::VisuallyLossless),
            ("already_optimized", CompressionMode::AlreadyOptimized),
            ("off", CompressionMode::Off),
        ] {
            assert_eq!(CompressionMode::from_db_value(value).expect("mode"), mode);
            assert_eq!(mode.as_str(), value);
        }
        assert!(CompressionMode::from_db_value("magical").is_err());
    }
}
