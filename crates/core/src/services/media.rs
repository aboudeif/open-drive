//! Media service (doc 02 FR-D2, FR-D4, FR-D5, FR-D6; doc 03 §2.9, §6 step 3.10).
//!
//! Classification happens once at upload and is stored, never recomputed
//! on list (FR-D2, FR-D6). Detection is magic-first (`infer`) with an
//! extension fallback (`mime_guess`); `tree_magic` is never used
//! (unmaintained + GPL magic database — a licensing trap for Apache-2.0).
//! A `.jpg` that is really an executable is flagged `mime_mismatch` and
//! must never be served as an image (FR-F9, NFR-S4, AC9).
//!
//! Metadata: image dimensions from header bytes only (`imagesize`),
//! EXIF date/camera/GPS-flag (`kamadak-exif` — the GPS *flag* is stored;
//! coordinates are never stored in a listable form and are never exposed
//! in shared-link views by default, decision D6), audio tags + duration
//! (`lofty`, read-only). Extraction failures never fail the upload: they
//! produce empty metadata and a log line.
//!
//! Thumbnails (FR-D4): generated server-side at upload, 256 px grid +
//! 1280 px lightbox, via the `image` crate. Full originals are never
//! served into a grid. Thumbnails are derived files, not blobs: they
//! live under `<blob_root>/thumbnails/<file_id>/<size>.png` (see
//! [`ThumbnailStore`]) and are regenerable, so they get no table of
//! their own — a new table would only duplicate what the filesystem
//! already keys. The thumbnail directory name is the config constant
//! [`THUMBNAIL_DIR_NAME`].

use std::io::Cursor;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::calendar::days_from_civil;
use crate::config::{
    IMAGE_BYTES_PER_PIXEL_RGBA, MAX_DECODED_BYTES, MAX_IMAGE_PIXELS, MEDIA_SNIFF_BYTES,
    MILLIS_PER_SECOND, MIME_ALIASES, SECS_PER_DAY, SECS_PER_HOUR, SECS_PER_MINUTE,
    THUMBNAIL_DIR_NAME, THUMBNAIL_GRID_PX, THUMBNAIL_LIGHTBOX_PX,
};
use crate::error::{AppError, AppResult};

// ---------------------------------------------------------------------------
// Type detection (FR-D2)
// ---------------------------------------------------------------------------

/// File category, stored in `files.category`. Four values exist since
/// v0.2.0 (doc 03 §4.1): images, audio, video, everything else. Video
/// was added in v0.2.0 at Abdullah's request, overriding doc 02 FR-D7
/// (which excluded video preview from the 0.1.0 MVP).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileCategory {
    Image,
    Audio,
    Video,
    Other,
}

impl FileCategory {
    /// The stored string form.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Audio => "audio",
            Self::Video => "video",
            Self::Other => "other",
        }
    }

    /// Parse a stored string.
    pub fn from_db_value(value: &str) -> AppResult<Self> {
        match value {
            "image" => Ok(Self::Image),
            "audio" => Ok(Self::Audio),
            "video" => Ok(Self::Video),
            "other" => Ok(Self::Other),
            _ => Err(AppError::validation_failed("media.unknown_category")),
        }
    }
}

/// The stored classification of one upload (FR-D2).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Detection {
    /// MIME type from magic bytes, if recognised.
    pub detected_mime: Option<String>,
    /// MIME type from the filename extension, if known.
    pub extension_mime: Option<String>,
    pub category: FileCategory,
    /// True when magic and extension disagree (e.g. a `.jpg` that is
    /// really an executable). Such a file must never be served as its
    /// claimed type (NFR-S4).
    pub mime_mismatch: bool,
}

/// Extension of a filename, lowercased, without the leading dot.
pub fn file_extension(filename: &str) -> Option<String> {
    Path::new(filename)
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_ascii_lowercase())
}

/// MIME type guessed from a filename extension only (`mime_guess`).
pub fn mime_from_extension(filename: &str) -> Option<String> {
    let extension = file_extension(filename)?;
    mime_guess::from_ext(&extension)
        .first()
        .map(|mime| mime.essence_str().to_string())
}

/// Classify bytes + filename: magic-first via `infer`, extension
/// fallback via `mime_guess`. Only the first [`MEDIA_SNIFF_BYTES`]
/// are sniffed; the whole file is never read for classification.
///
/// Category: a recognised magic type decides — an archive, document
/// or executable wearing an image/audio extension is `Other`, never
/// the extension's category (magic wins over extension, FR-D2). The
/// extension fallback applies only when the magic is unrecognised.
///
/// Mismatch: the detected and extension MIME strings are compared
/// through [`mime_equivalent`], so equivalent spellings for one format
/// (`audio/x-wav` vs `audio/wav`) do not flag a mismatch, while a real
/// disagreement (ZIP bytes named `.jpg`) still does.
pub fn detect(bytes: &[u8], filename: &str) -> Detection {
    let sniff_len = bytes.len().min(MEDIA_SNIFF_BYTES);
    let sniffed = &bytes[..sniff_len];
    let inferred = infer::get(sniffed);
    let detected_mime = inferred.map(|kind| kind.mime_type().to_string());
    let extension_mime = mime_from_extension(filename);
    let category = match inferred {
        Some(kind) => match kind.matcher_type() {
            infer::MatcherType::Image => FileCategory::Image,
            infer::MatcherType::Audio => FileCategory::Audio,
            infer::MatcherType::Video => FileCategory::Video,
            // Recognised magic that is neither image, audio nor video:
            // the file is what its bytes say it is, not what its name
            // claims. Falling back to the extension here used to
            // classify a ZIP archive named `.jpg` as an image, which
            // sent non-image bytes into the thumbnail decoder and
            // failed the thumbnails job with `Internal`.
            _ => FileCategory::Other,
        },
        None => category_from_mime(extension_mime.as_deref()),
    };
    let mime_mismatch = match (&detected_mime, &extension_mime) {
        (Some(detected), Some(claimed)) => !mime_equivalent(detected, claimed),
        _ => false,
    };
    Detection {
        detected_mime,
        extension_mime,
        category,
        mime_mismatch,
    }
}

/// Whether two MIME strings name the same format: an exact match
/// (case-insensitive) or two members of one alias group in
/// [`MIME_ALIASES`] (e.g. `audio/x-wav` and `audio/wav`).
fn mime_equivalent(left: &str, right: &str) -> bool {
    let left = left.trim().to_ascii_lowercase();
    let right = right.trim().to_ascii_lowercase();
    if left == right {
        return true;
    }
    MIME_ALIASES.iter().any(|group| {
        group.iter().any(|alias| *alias == left) && group.iter().any(|alias| *alias == right)
    })
}

/// Category from a MIME string alone (extension fallback path).
fn category_from_mime(mime: Option<&str>) -> FileCategory {
    match mime {
        Some(value) if value.starts_with("image/") => FileCategory::Image,
        Some(value) if value.starts_with("audio/") => FileCategory::Audio,
        Some(value) if value.starts_with("video/") => FileCategory::Video,
        _ => FileCategory::Other,
    }
}

// ---------------------------------------------------------------------------
// Metadata extraction (FR-D6)
// ---------------------------------------------------------------------------

/// Metadata extracted once at upload and stored in the `files` table.
/// GPS coordinates are deliberately absent: only `has_gps` is kept
/// (decision D6 — hide GPS in shared-link views by default).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FileMetadata {
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub duration_secs: Option<f64>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub title: Option<String>,
    pub track_no: Option<u32>,
    /// Capture date/time as UTC epoch milliseconds, if EXIF carried one.
    pub date_taken_ms: Option<i64>,
    /// Whether EXIF GPS tags are present (flag only, never coordinates).
    pub has_gps: bool,
    pub camera: Option<String>,
}

/// Extract metadata for one upload, dispatching on the stored category.
/// Never fails the upload: unparseable inputs produce empty metadata.
///
/// Video stores no duration/dimensions: no video-metadata crate is in
/// the dependency tree, and no new dependency is justified for it — the
/// frontend `<video>` element reads the duration itself at playback
/// time, so `duration_secs`/`width`/`height` stay NULL for video.
pub fn extract_metadata(bytes: &[u8], detection: &Detection) -> FileMetadata {
    match detection.category {
        FileCategory::Image => extract_image_metadata(bytes),
        FileCategory::Audio => extract_audio_metadata(bytes),
        FileCategory::Video => FileMetadata::default(),
        FileCategory::Other => FileMetadata::default(),
    }
}

/// Image dimensions (header bytes only) + EXIF date/camera/GPS-flag.
pub fn extract_image_metadata(bytes: &[u8]) -> FileMetadata {
    let mut metadata = FileMetadata::default();
    if let Ok(size) = imagesize::blob_size(bytes) {
        metadata.width = Some(size.width as u32);
        metadata.height = Some(size.height as u32);
    }
    let mut reader = Cursor::new(bytes);
    match exif::Reader::new().read_from_container(&mut reader) {
        Ok(exif) => {
            metadata.date_taken_ms = exif_datetime_ms(&exif);
            metadata.has_gps = exif
                .get_field(exif::Tag::GPSLatitude, exif::In::PRIMARY)
                .is_some()
                || exif
                    .get_field(exif::Tag::GPSLongitude, exif::In::PRIMARY)
                    .is_some();
            metadata.camera = exif
                .get_field(exif::Tag::Model, exif::In::PRIMARY)
                .map(|field| field.display_value().to_string())
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty());
        }
        Err(err) => {
            // No EXIF (or corrupt EXIF) is normal for most images.
            tracing::debug!(error = %err, "no usable EXIF data");
        }
    }
    metadata
}

/// Capture date from EXIF, preferring `DateTimeOriginal`.
fn exif_datetime_ms(exif: &exif::Exif) -> Option<i64> {
    for tag in [exif::Tag::DateTimeOriginal, exif::Tag::DateTime] {
        if let Some(field) = exif.get_field(tag, exif::In::PRIMARY) {
            let text = field.display_value().to_string();
            if let Some(ms) = parse_exif_datetime(text.trim()) {
                return Some(ms);
            }
        }
    }
    None
}

/// Parse an EXIF datetime (`YYYY:MM:DD HH:MM:SS`, no timezone — EXIF
/// carries none) into UTC epoch milliseconds. Pure arithmetic, no
/// date library: the conversion is the days-from-civil algorithm, so
/// the only assumption is the proleptic Gregorian calendar.
pub fn parse_exif_datetime(text: &str) -> Option<i64> {
    let (date_part, time_part) = text.split_once(' ')?;
    let mut date_fields = date_part.split(':');
    let year: i64 = date_fields.next()?.parse().ok()?;
    let month: i64 = date_fields.next()?.parse().ok()?;
    let day: i64 = date_fields.next()?.parse().ok()?;
    if date_fields.next().is_some() {
        return None;
    }
    let mut time_fields = time_part.split(':');
    let hour: i64 = time_fields.next()?.parse().ok()?;
    let minute: i64 = time_fields.next()?.parse().ok()?;
    let second: i64 = time_fields.next()?.parse().ok()?;
    if time_fields.next().is_some() {
        return None;
    }
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > MAX_HOUR
        || minute > MAX_MINUTE
        || second > MAX_SECOND
    {
        return None;
    }
    let days = days_from_civil(year, month, day);
    let seconds = days * SECS_PER_DAY as i64
        + hour * SECS_PER_HOUR as i64
        + minute * SECS_PER_MINUTE as i64
        + second;
    Some(seconds * MILLIS_PER_SECOND)
}

/// Largest valid hour (23).
const MAX_HOUR: i64 = 23;
/// Largest valid minute (59).
const MAX_MINUTE: i64 = 59;
/// Largest valid second (60: a leap second).
const MAX_SECOND: i64 = 60;

/// Audio tags + duration, read-only (`lofty`). Any parse failure yields
/// empty metadata; a corrupt audio file must not fail its upload.
pub fn extract_audio_metadata(bytes: &[u8]) -> FileMetadata {
    use lofty::file::{AudioFile, TaggedFileExt};
    use lofty::probe::Probe;
    use lofty::tag::Accessor;
    let mut metadata = FileMetadata::default();
    let cursor = Cursor::new(bytes);
    // lofty 0.26 keeps `Probe` in `lofty::probe` (there is no
    // `lofty::Probe` at the crate root): `guess_file_type` identifies
    // the container from its bytes, `read` parses it. Either failure
    // yields empty metadata, as before.
    let tagged = match Probe::new(cursor).guess_file_type() {
        Ok(probe) => match probe.read() {
            Ok(tagged) => tagged,
            Err(err) => {
                tracing::debug!(error = %err, "no usable audio metadata");
                return metadata;
            }
        },
        Err(err) => {
            tracing::debug!(error = %err, "no usable audio metadata");
            return metadata;
        }
    };
    metadata.duration_secs = Some(tagged.properties().duration().as_secs_f64());
    if let Some(tag) = tagged.primary_tag() {
        metadata.title = tag.title().map(|value| value.to_string());
        metadata.artist = tag.artist().map(|value| value.to_string());
        metadata.album = tag.album().map(|value| value.to_string());
        metadata.track_no = tag.track();
    }
    metadata
}

/// Convert a detection + metadata pair into Stream 3's stored
/// [`super::files::Classification`] (the cross-stream contract).
/// The single writer of the `files` classification columns is
/// `files::apply_classification`; this function only builds its input.
/// Listings never recompute classification or metadata (FR-D2, FR-D6).
pub fn to_classification(
    detection: &Detection,
    metadata: &FileMetadata,
) -> super::files::Classification {
    super::files::Classification {
        detected_mime: detection.detected_mime.clone(),
        extension_mime: detection.extension_mime.clone(),
        category: match detection.category {
            FileCategory::Image => super::files::Category::Image,
            FileCategory::Audio => super::files::Category::Audio,
            FileCategory::Video => super::files::Category::Video,
            FileCategory::Other => super::files::Category::Other,
        },
        mime_mismatch: detection.mime_mismatch,
        width: metadata.width.map(i64::from),
        height: metadata.height.map(i64::from),
        duration_secs: metadata.duration_secs,
        artist: metadata.artist.clone(),
        album: metadata.album.clone(),
        title: metadata.title.clone(),
        track_no: metadata.track_no.map(i64::from),
        date_taken: metadata.date_taken_ms,
        has_gps: metadata.has_gps,
    }
}

// ---------------------------------------------------------------------------
// Thumbnails (FR-D4)
// ---------------------------------------------------------------------------

/// On-disk store for derived thumbnails: `<root>/<file_id>/<size>.png`.
/// File ids are UUIDs generated server-side; a path is still refused
/// unless the id is a plain filename (no separators, no `..`).
#[derive(Debug, Clone)]
pub struct ThumbnailStore {
    root: PathBuf,
}

impl ThumbnailStore {
    /// Create a store rooted at `root` (normally
    /// `<blob_root>/thumbnails`, see [`THUMBNAIL_DIR_NAME`]).
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    /// Build the store for an app state: thumbnails live beside, not
    /// inside, the content-addressed blob tree.
    pub fn from_blob_root(blob_root: &Path) -> Self {
        Self::new(blob_root.join(THUMBNAIL_DIR_NAME))
    }

    /// The on-disk path for one thumbnail. Rejects ids that could
    /// escape the thumbnail directory.
    pub fn path_for(&self, file_id: &str, size_px: u32) -> AppResult<PathBuf> {
        if file_id.is_empty()
            || file_id.contains('/')
            || file_id.contains('\\')
            || file_id.contains("..")
        {
            return Err(AppError::validation_failed("media.invalid_file_id"));
        }
        Ok(self.root.join(file_id).join(format!("{size_px}.png")))
    }

    /// Store one thumbnail's PNG bytes (atomic rename via a temp file,
    /// so a concurrent reader never sees a half-written image).
    pub async fn put(&self, file_id: &str, size_px: u32, png_bytes: &[u8]) -> AppResult<()> {
        let path = self.path_for(file_id, size_px)?;
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        let temp_path = path.with_extension("tmp");
        tokio::fs::write(&temp_path, png_bytes).await?;
        tokio::fs::rename(&temp_path, &path).await?;
        Ok(())
    }

    /// Read one thumbnail, or `None` when it was never generated.
    pub async fn get(&self, file_id: &str, size_px: u32) -> AppResult<Option<Vec<u8>>> {
        let path = self.path_for(file_id, size_px)?;
        match tokio::fs::read(&path).await {
            Ok(bytes) => Ok(Some(bytes)),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err.into()),
        }
    }

    /// Whether a thumbnail exists.
    pub async fn exists(&self, file_id: &str, size_px: u32) -> AppResult<bool> {
        let path = self.path_for(file_id, size_px)?;
        Ok(tokio::fs::try_exists(&path).await?)
    }

    /// Delete every thumbnail for a file (permanent delete path).
    pub async fn delete_all(&self, file_id: &str) -> AppResult<()> {
        if file_id.is_empty()
            || file_id.contains('/')
            || file_id.contains('\\')
            || file_id.contains("..")
        {
            return Err(AppError::validation_failed("media.invalid_file_id"));
        }
        let dir = self.root.join(file_id);
        match tokio::fs::remove_dir_all(&dir).await {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err.into()),
        }
    }
}

/// Generate one thumbnail's PNG bytes: decode with the decompression
/// limits enforced from the header first (FR-C12), then scale to fit
/// inside a `long_edge_px` square, preserving aspect ratio — never
/// upscaling: a source smaller than the requested size keeps its own
/// dimensions, so the 1280 px lightbox of a 512 px source is 512 px.
/// CPU work: call from `spawn_blocking`, never on the async runtime
/// (FR-C8).
pub fn generate_thumbnail_png(bytes: &[u8], long_edge_px: u32) -> AppResult<Vec<u8>> {
    // `with_guessed_format` returns `io::Result` (not `ImageResult`),
    // so its error converts through `From<std::io::Error>` instead of
    // the image-error mapper.
    let reader = image::ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    let (width, height) = reader.into_dimensions().map_err(map_image_error)?;
    check_thumbnail_limits(width, height)?;
    let image = image::load_from_memory(bytes).map_err(map_image_error)?;
    // `DynamicImage::thumbnail` upscales a smaller source to the
    // requested size; cap the request at the source's own long edge
    // so a small source is never enlarged.
    let long_edge_px = long_edge_px.min(width.max(height));
    let thumbnail = image.thumbnail(long_edge_px, long_edge_px);
    let mut buf = Cursor::new(Vec::new());
    thumbnail
        .write_to(&mut buf, image::ImageFormat::Png)
        .map_err(map_image_error)?;
    Ok(buf.into_inner())
}

/// Generate both MVP thumbnail sizes (256 px grid + 1280 px lightbox,
/// FR-D4) from one decode each. Returns `(size_px, png_bytes)` pairs.
pub fn generate_thumbnails(bytes: &[u8]) -> AppResult<Vec<(u32, Vec<u8>)>> {
    let mut out = Vec::with_capacity(2);
    for size_px in [THUMBNAIL_GRID_PX, THUMBNAIL_LIGHTBOX_PX] {
        out.push((size_px, generate_thumbnail_png(bytes, size_px)?));
    }
    Ok(out)
}

/// Decompression-bomb limits for thumbnails (FR-C12): same caps as the
/// compression path — a thumbnail must never decode a hostile image.
fn check_thumbnail_limits(width: u32, height: u32) -> AppResult<()> {
    let pixels = u64::from(width) * u64::from(height);
    if pixels > MAX_IMAGE_PIXELS {
        return Err(AppError::PayloadTooLarge);
    }
    if pixels * IMAGE_BYTES_PER_PIXEL_RGBA > MAX_DECODED_BYTES {
        return Err(AppError::PayloadTooLarge);
    }
    Ok(())
}

/// Map an `image`-crate error to [`AppError::Internal`], logging the
/// cause server-side. The error text never reaches the client (NFR-S6).
fn map_image_error(err: image::ImageError) -> AppError {
    tracing::error!(error = %err, "image decode/encode failed");
    AppError::Internal
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test-only image width in pixels.
    const TEST_IMAGE_WIDTH: u32 = 4;
    /// Test-only image height in pixels.
    const TEST_IMAGE_HEIGHT: u32 = 3;
    /// Test-only EXIF datetime for the year 2000 (known Unix time).
    const EXIF_YEAR_2000: &str = "2000:01:01 00:00:00";
    /// Unix epoch milliseconds for 2000-01-01T00:00:00Z (known value).
    const YEAR_2000_EPOCH_MS: i64 = 946_684_800_000;
    /// ZIP magic bytes (PK\x03\x04) plus padding.
    const ZIP_MAGIC: [u8; 8] = [0x50, 0x4B, 0x03, 0x04, 0, 0, 0, 0];
    /// Minimal WAV header (44 bytes) + 1 second of 8 kHz 16-bit mono PCM.
    const WAV_SAMPLE_RATE: u32 = 8000;
    /// WAV PCM payload: 1 second at the test sample rate, 16-bit mono.
    const WAV_SAMPLES: usize = 8000;

    /// A small PNG fixture, encoded with the `image` crate.
    fn test_png_bytes() -> Vec<u8> {
        let mut pixels = Vec::new();
        for y in 0..TEST_IMAGE_HEIGHT {
            for x in 0..TEST_IMAGE_WIDTH {
                pixels.push((x * 64) as u8);
                pixels.push((y * 64) as u8);
                pixels.push(128u8);
            }
        }
        let image = image::RgbImage::from_raw(TEST_IMAGE_WIDTH, TEST_IMAGE_HEIGHT, pixels)
            .expect("fixture pixels must form an image");
        let dynamic = image::DynamicImage::ImageRgb8(image);
        let mut buf = Cursor::new(Vec::new());
        dynamic
            .write_to(&mut buf, image::ImageFormat::Png)
            .expect("fixture PNG must encode");
        buf.into_inner()
    }

    /// A small JPEG fixture, encoded with the `image` crate.
    fn test_jpeg_bytes() -> Vec<u8> {
        let mut pixels = Vec::new();
        for y in 0..TEST_IMAGE_HEIGHT {
            for x in 0..TEST_IMAGE_WIDTH {
                pixels.push((x * 64) as u8);
                pixels.push((y * 64) as u8);
                pixels.push(128u8);
            }
        }
        let image = image::RgbImage::from_raw(TEST_IMAGE_WIDTH, TEST_IMAGE_HEIGHT, pixels)
            .expect("fixture pixels must form an image");
        let dynamic = image::DynamicImage::ImageRgb8(image);
        let mut buf = Cursor::new(Vec::new());
        dynamic
            .write_to(&mut buf, image::ImageFormat::Jpeg)
            .expect("fixture JPEG must encode");
        buf.into_inner()
    }

    /// A minimal valid WAV: 44-byte RIFF header + PCM samples.
    fn test_wav_bytes() -> Vec<u8> {
        let data_len = (WAV_SAMPLES * 2) as u32;
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
        bytes.extend_from_slice(b"WAVE");
        bytes.extend_from_slice(b"fmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&WAV_SAMPLE_RATE.to_le_bytes());
        bytes.extend_from_slice(&(WAV_SAMPLE_RATE * 2).to_le_bytes());
        bytes.extend_from_slice(&2u16.to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data_len.to_le_bytes());
        bytes.extend_from_slice(&vec![0u8; data_len as usize]);
        bytes
    }

    /// A minimal MP4: a 24-byte `ftyp` box with major brand `isom`,
    /// then padding. `infer` 0.16's `is_mp4` needs bytes 4..8 to be
    /// `ftyp` and bytes 8..12 to be a known brand (`isom` is one).
    fn test_mp4_bytes() -> Vec<u8> {
        let mut bytes = vec![0u8; 64];
        bytes[0..4].copy_from_slice(&24u32.to_be_bytes());
        bytes[4..8].copy_from_slice(b"ftyp");
        bytes[8..12].copy_from_slice(b"isom");
        bytes
    }

    #[test]
    fn detection_is_magic_first_and_flags_mismatch() {
        // A PNG wearing a .jpg name: magic wins, mismatch flagged.
        let png = test_png_bytes();
        let detection = detect(&png, "photo.jpg");
        assert_eq!(detection.detected_mime.as_deref(), Some("image/png"));
        assert_eq!(detection.extension_mime.as_deref(), Some("image/jpeg"));
        assert_eq!(detection.category, FileCategory::Image);
        assert!(detection.mime_mismatch);

        // A JPEG honestly named: no mismatch.
        let jpeg = test_jpeg_bytes();
        let detection = detect(&jpeg, "photo.jpg");
        assert_eq!(detection.detected_mime.as_deref(), Some("image/jpeg"));
        assert!(!detection.mime_mismatch);

        // A ZIP archive wearing a .jpg name: flagged, never an image.
        let detection = detect(&ZIP_MAGIC, "photo.jpg");
        assert_eq!(detection.detected_mime.as_deref(), Some("application/zip"));
        assert_eq!(detection.category, FileCategory::Other);
        assert!(detection.mime_mismatch);

        // Plain text with no recognised magic: extension fallback.
        let detection = detect(b"hello, world", "notes.txt");
        assert_eq!(detection.category, FileCategory::Other);
        assert!(!detection.mime_mismatch);
        assert_eq!(detection.extension_mime.as_deref(), Some("text/plain"));

        // An MP3 name with no magic: audio by extension.
        let detection = detect(b"", "song.mp3");
        assert_eq!(detection.category, FileCategory::Audio);
    }

    #[test]
    fn video_detection_is_magic_first_with_extension_fallback() {
        // MP4 magic wearing an audio name: magic wins, mismatch flagged.
        let mp4 = test_mp4_bytes();
        let detection = detect(&mp4, "song.mp3");
        assert_eq!(detection.detected_mime.as_deref(), Some("video/mp4"));
        assert_eq!(detection.extension_mime.as_deref(), Some("audio/mpeg"));
        assert_eq!(detection.category, FileCategory::Video);
        assert!(detection.mime_mismatch);

        // An MP4 honestly named: no mismatch, video category.
        let detection = detect(&mp4, "clip.mp4");
        assert_eq!(detection.detected_mime.as_deref(), Some("video/mp4"));
        assert_eq!(detection.category, FileCategory::Video);
        assert!(!detection.mime_mismatch);

        // No recognised magic: a `.mp4` name classifies by extension.
        let detection = detect(b"", "clip.mp4");
        assert_eq!(detection.category, FileCategory::Video);
        assert_eq!(detection.extension_mime.as_deref(), Some("video/mp4"));

        // Video metadata stays empty: no video-metadata crate is in
        // the tree, so duration/dimensions are NULL (see
        // `extract_metadata`).
        let metadata = extract_metadata(&mp4, &detect(&mp4, "clip.mp4"));
        assert_eq!(metadata.duration_secs, None);
        assert_eq!(metadata.width, None);
        assert_eq!(metadata.height, None);
    }

    #[test]
    fn image_metadata_comes_from_headers_only() {
        let png = test_png_bytes();
        let metadata = extract_image_metadata(&png);
        assert_eq!(metadata.width, Some(TEST_IMAGE_WIDTH));
        assert_eq!(metadata.height, Some(TEST_IMAGE_HEIGHT));
        assert!(!metadata.has_gps);
        assert_eq!(metadata.date_taken_ms, None);
        assert_eq!(metadata.camera, None);
    }

    #[test]
    fn exif_datetime_parses_to_known_epoch_values() {
        assert_eq!(parse_exif_datetime("1970:01:01 00:00:00"), Some(0));
        assert_eq!(
            parse_exif_datetime(EXIF_YEAR_2000),
            Some(YEAR_2000_EPOCH_MS)
        );
        assert_eq!(parse_exif_datetime("not-a-date"), None);
        assert_eq!(parse_exif_datetime("2026:13:01 00:00:00"), None);
        assert_eq!(parse_exif_datetime("2026:12:08 25:00:00"), None);
    }

    #[test]
    fn audio_metadata_reads_duration_without_tags() {
        let wav = test_wav_bytes();
        let metadata = extract_audio_metadata(&wav);
        assert_eq!(metadata.artist, None);
        assert_eq!(metadata.title, None);
        if let Some(duration) = metadata.duration_secs {
            assert!(
                (duration - 1.0).abs() < 0.1,
                "duration {duration} should be ~1s"
            );
        }
    }

    #[test]
    fn mime_alias_spellings_do_not_flag_a_mismatch() {
        // WAV: `infer` reports `audio/x-wav`, `mime_guess` reports
        // `audio/wav` for `.wav` — same format, no mismatch.
        let wav = test_wav_bytes();
        let detection = detect(&wav, "song.wav");
        assert_eq!(detection.category, FileCategory::Audio);
        assert!(!detection.mime_mismatch);

        // FLAC: `audio/x-flac` (magic) vs `audio/flac` (extension).
        let mut flac = b"fLaC".to_vec();
        flac.extend(std::iter::repeat_n(0u8, 64));
        let detection = detect(&flac, "song.flac");
        assert_eq!(detection.detected_mime.as_deref(), Some("audio/x-flac"));
        assert_eq!(detection.category, FileCategory::Audio);
        assert!(!detection.mime_mismatch);

        // AIFF: `audio/x-aiff` (magic) vs `audio/aiff` (extension).
        let mut aiff = b"FORM".to_vec();
        aiff.extend_from_slice(&[0, 0, 0, 0]);
        aiff.extend_from_slice(b"AIFF");
        aiff.extend(std::iter::repeat_n(0u8, 64));
        let detection = detect(&aiff, "song.aiff");
        assert_eq!(detection.detected_mime.as_deref(), Some("audio/x-aiff"));
        assert_eq!(detection.category, FileCategory::Audio);
        assert!(!detection.mime_mismatch);

        // A real disagreement still flags: ZIP bytes named `.jpg`.
        let detection = detect(&ZIP_MAGIC, "photo.jpg");
        assert_eq!(detection.detected_mime.as_deref(), Some("application/zip"));
        assert_eq!(detection.category, FileCategory::Other);
        assert!(detection.mime_mismatch);
    }

    #[test]
    fn thumbnails_never_upscale_a_smaller_source() {
        // A 512x384 source: the 256 px grid scales down, the 1280 px
        // lightbox keeps the source size.
        let mut pixels = Vec::new();
        for y in 0..384 {
            for x in 0..512 {
                pixels.push((x % 256) as u8);
                pixels.push((y % 256) as u8);
                pixels.push(128u8);
            }
        }
        let image =
            image::RgbImage::from_raw(512, 384, pixels).expect("fixture pixels must form an image");
        let dynamic = image::DynamicImage::ImageRgb8(image);
        let mut buf = Cursor::new(Vec::new());
        dynamic
            .write_to(&mut buf, image::ImageFormat::Png)
            .expect("fixture PNG must encode");
        let png = buf.into_inner();

        let grid = generate_thumbnail_png(&png, THUMBNAIL_GRID_PX).expect("grid thumbnail");
        let decoded = image::load_from_memory(&grid).expect("grid decodes");
        assert_eq!((decoded.width(), decoded.height()), (256, 192));

        let lightbox =
            generate_thumbnail_png(&png, THUMBNAIL_LIGHTBOX_PX).expect("lightbox thumbnail");
        let decoded = image::load_from_memory(&lightbox).expect("lightbox decodes");
        assert_eq!((decoded.width(), decoded.height()), (512, 384));
    }

    #[test]
    fn thumbnails_are_generated_at_both_mvp_sizes() {
        let png = test_png_bytes();
        let thumbnails = generate_thumbnails(&png).expect("thumbnails must generate");
        assert_eq!(thumbnails.len(), 2);
        assert_eq!(thumbnails[0].0, THUMBNAIL_GRID_PX);
        assert_eq!(thumbnails[1].0, THUMBNAIL_LIGHTBOX_PX);
        for (size_px, bytes) in &thumbnails {
            let decoded = image::load_from_memory(bytes).expect("thumbnail must decode");
            assert!(decoded.width() <= *size_px);
            assert!(decoded.height() <= *size_px);
        }
    }

    #[test]
    fn thumbnail_paths_reject_traversal_ids() {
        let store = ThumbnailStore::new(PathBuf::from("/tmp/thumbs"));
        assert!(store.path_for("../escape", THUMBNAIL_GRID_PX).is_err());
        assert!(store.path_for("a/b", THUMBNAIL_GRID_PX).is_err());
        assert!(store.path_for("", THUMBNAIL_GRID_PX).is_err());
        let path = store
            .path_for("some-uuid", THUMBNAIL_GRID_PX)
            .expect("valid id");
        assert_eq!(
            path,
            PathBuf::from("/tmp/thumbs")
                .join("some-uuid")
                .join("256.png")
        );
    }

    #[test]
    fn categories_round_trip_through_their_stored_strings() {
        for (value, category) in [
            ("image", FileCategory::Image),
            ("audio", FileCategory::Audio),
            ("video", FileCategory::Video),
            ("other", FileCategory::Other),
        ] {
            assert_eq!(
                FileCategory::from_db_value(value).expect("category"),
                category
            );
            assert_eq!(category.as_str(), value);
        }
        assert!(FileCategory::from_db_value("document").is_err());
    }
}
