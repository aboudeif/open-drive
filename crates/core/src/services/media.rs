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
//! EXIF date/orientation/camera/GPS coordinates (`kamadak-exif` —
//! coordinates are stored per FR-D6, decision D6, and are never
//! exposed in shared-link views), audio tags + duration + embedded
//! artwork (`lofty`, read-only), video duration/dimensions/codec +
//! embedded cover art (pure-Rust ISOBMFF/EBML parser in
//! [`super::video`], decision D-07: no ffprobe, no external binary).
//! Extraction failures never fail the upload: they produce empty
//! metadata and a log line.
//!
//! Thumbnails (FR-D4): generated server-side at upload, 256 px grid +
//! 512 px desktop grid + 1280 px lightbox, via the `image` crate. Full originals are never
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
    AUDIO_ARTWORK_MAX_BYTES, AUDIO_MP4_EXTENSIONS, IMAGE_BYTES_PER_PIXEL_RGBA, MAX_DECODED_BYTES,
    MAX_IMAGE_PIXELS, MEDIA_SNIFF_BYTES, MILLIS_PER_SECOND, MIME_ALIASES, SECS_PER_DAY,
    SECS_PER_HOUR, SECS_PER_MINUTE, THUMBNAIL_DIR_NAME, THUMBNAIL_SIZES_PX,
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

/// The canonical MIME type for audio in an MP4 container
/// (`audio/m4a` is not a type browsers recognise; see
/// [`disambiguate_mp4_container`]).
const AUDIO_MP4_MIME: &str = "audio/mp4";
/// The canonical MIME type for video in an MP4 container.
const VIDEO_MP4_MIME: &str = "video/mp4";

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
    // MP4-family containers need track-based disambiguation (item 7a).
    let (category, detected_mime) =
        disambiguate_mp4_container(sniffed, filename, category, detected_mime);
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

/// MP4-container disambiguation (review-fix item 7a): `infer`
/// matches major brands `isom` / `mp42` as video before it ever
/// tries the audio matchers, so an `.m4a` whose encoder wrote one of
/// those brands is misread as `video/mp4`. Decide by TRACK content
/// instead (pure-Rust container walk, decision D-07): a video track
/// present means video; audio-only tracks mean audio. When the sniff
/// window holds no track information (the `moov` box usually sits
/// past the 8 KiB sniff), the filename extension decides: `.m4a` /
/// `.m4b` / `.m4p` are audio-only containers, anything else keeps
/// `infer`'s answer. An audio verdict also rewrites the detected
/// MIME to the canonical `audio/mp4` (browsers do not recognise
/// `audio/m4a`, and `video/mp4` on an audio file lies to every
/// probe); a video verdict likewise normalises to `video/mp4`.
fn disambiguate_mp4_container(
    sniffed: &[u8],
    filename: &str,
    category: FileCategory,
    detected_mime: Option<String>,
) -> (FileCategory, Option<String>) {
    let is_mp4_container = matches!(
        detected_mime.as_deref(),
        Some("video/mp4") | Some("audio/m4a")
    );
    if !is_mp4_container {
        return (category, detected_mime);
    }
    let tracks = super::video::container_tracks(sniffed);
    if tracks.has_video {
        return (FileCategory::Video, Some(VIDEO_MP4_MIME.to_string()));
    }
    if tracks.has_audio {
        return (FileCategory::Audio, Some(AUDIO_MP4_MIME.to_string()));
    }
    // No track information in the sniff window: the extension is the
    // only signal left.
    if file_extension(filename)
        .as_deref()
        .is_some_and(|ext| AUDIO_MP4_EXTENSIONS.contains(&ext))
    {
        (FileCategory::Audio, Some(AUDIO_MP4_MIME.to_string()))
    } else {
        (category, detected_mime)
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
/// GPS coordinates are stored (Phase 2 item 2.9, FR-D6, decision D6)
/// but are never exposed in shared-link views: the share preview
/// carries its own minimal shape (see `shares::PreviewItem`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FileMetadata {
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub duration_secs: Option<f64>,
    pub artist: Option<String>,
    pub album: Option<String>,
    /// Audio genre tag (review-fix item 7e: the Music Genres
    /// grouping derives from this, like Albums/Artists derive from
    /// `album` / `artist`).
    pub genre: Option<String>,
    pub title: Option<String>,
    pub track_no: Option<u32>,
    /// Capture date/time as UTC epoch milliseconds, if EXIF carried one.
    pub date_taken_ms: Option<i64>,
    /// Whether a usable EXIF GPS coordinate pair is stored.
    pub has_gps: bool,
    /// GPS latitude in decimal degrees (-90..=90), if EXIF carried one.
    pub gps_latitude: Option<f64>,
    /// GPS longitude in decimal degrees (-180..=180), if EXIF carried one.
    pub gps_longitude: Option<f64>,
    /// EXIF orientation (1–8), if EXIF carried a valid one.
    pub orientation: Option<u8>,
    pub camera: Option<String>,
    /// Video codec fourcc (e.g. `avc1`), stored verbatim.
    pub codec: Option<String>,
    /// Embedded audio cover art, in-memory only: never a DB column —
    /// the bytes are decoded into thumbnails by the thumbnails job
    /// and only `has_artwork` is persisted (item 2.4).
    #[serde(skip)]
    pub artwork: Option<Vec<u8>>,
    /// Embedded video cover art (MP4 `covr` / Matroska attached
    /// picture, item 2.3), in-memory only like `artwork`: the
    /// thumbnails job decodes it into the video's poster and only
    /// `has_artwork` is persisted. A video without embedded cover
    /// art has no poster — no frame is ever fabricated.
    #[serde(skip)]
    pub video_cover_art: Option<Vec<u8>>,
}

impl FileMetadata {
    /// Overwrite the audio fields with a full-file re-extraction's
    /// values wherever the re-extraction found one (item 2.8): tags
    /// at end-of-file are invisible to the 8 KiB sniff, but a failed
    /// full-file read must not erase what the sniff did find.
    pub fn merge_full_audio(&mut self, full: FileMetadata) {
        if full.duration_secs.is_some() {
            self.duration_secs = full.duration_secs;
        }
        if full.title.is_some() {
            self.title = full.title;
        }
        if full.artist.is_some() {
            self.artist = full.artist;
        }
        if full.album.is_some() {
            self.album = full.album;
        }
        if full.genre.is_some() {
            self.genre = full.genre;
        }
        if full.track_no.is_some() {
            self.track_no = full.track_no;
        }
        if full.artwork.is_some() {
            self.artwork = full.artwork;
        }
    }
}

/// Smallest valid EXIF orientation value (1: no rotation).
const EXIF_ORIENTATION_MIN: u8 = 1;
/// Largest valid EXIF orientation value (8: rotate 90° CCW).
const EXIF_ORIENTATION_MAX: u8 = 8;
/// Largest valid GPS latitude in decimal degrees.
const GPS_LATITUDE_MAX: f64 = 90.0;
/// Largest valid GPS longitude in decimal degrees.
const GPS_LONGITUDE_MAX: f64 = 180.0;
/// Minutes in one degree (GPS DMS → decimal conversion).
const GPS_MINUTES_PER_DEGREE: f64 = 60.0;
/// Seconds in one degree (GPS DMS → decimal conversion).
const GPS_SECONDS_PER_DEGREE: f64 = 3600.0;

/// Extract metadata for one upload, dispatching on the stored category.
/// Never fails the upload: unparseable inputs produce empty metadata.
///
/// Video is parsed by the pure-Rust parser in [`super::video`]
/// (decision D-07): duration, dimensions and codec come from the
/// container itself. A truncated input — e.g. the 8 KiB finalize
/// sniff, which usually cannot see `moov` at end-of-file — yields
/// empty video metadata; the jobs' full-bytes classification is the
/// real extraction path.
pub fn extract_metadata(bytes: &[u8], detection: &Detection) -> FileMetadata {
    match detection.category {
        FileCategory::Image => extract_image_metadata(bytes),
        FileCategory::Audio => extract_audio_metadata(bytes),
        FileCategory::Video => {
            let video = super::video::extract_video_metadata(bytes);
            FileMetadata {
                width: video.width,
                height: video.height,
                duration_secs: video.duration_secs,
                codec: video.codec,
                // Cover art comes from the same container walk
                // (item 2.3): a video with no embedded still image
                // has no poster, and the thumbnails job stores
                // nothing for it.
                video_cover_art: super::video::extract_video_cover_art(bytes),
                ..FileMetadata::default()
            }
        }
        FileCategory::Other => FileMetadata::default(),
    }
}

/// Image dimensions (header bytes only) + EXIF date/orientation/
/// camera/GPS coordinates.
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
            let (latitude, longitude) = exif_gps_coords(&exif);
            metadata.gps_latitude = latitude;
            metadata.gps_longitude = longitude;
            metadata.has_gps = latitude.is_some() && longitude.is_some();
            metadata.camera = exif_camera(&exif);
            metadata.orientation = exif_orientation(&exif);
        }
        Err(err) => {
            // No EXIF (or corrupt EXIF) is normal for most images.
            tracing::debug!(error = %err, "no usable EXIF data");
        }
    }
    metadata
}

/// EXIF orientation (1–8); any other value is not an orientation
/// and is discarded rather than stored.
fn exif_orientation(exif: &exif::Exif) -> Option<u8> {
    exif.get_field(exif::Tag::Orientation, exif::In::PRIMARY)
        .and_then(|field| field.value.get_uint(0))
        .and_then(|value| u8::try_from(value).ok())
        .filter(|value| *value >= EXIF_ORIENTATION_MIN && *value <= EXIF_ORIENTATION_MAX)
}

/// EXIF camera as one string: `Make Model`, collapsing the
/// duplication when `Model` already starts with `Make` (e.g. Make
/// `Canon`, Model `Canon EOS 5D` → `Canon EOS 5D`), and falling back
/// to whichever of the two is present.
fn exif_camera(exif: &exif::Exif) -> Option<String> {
    let make = exif_text_field(exif, exif::Tag::Make);
    let model = exif_text_field(exif, exif::Tag::Model);
    match (make, model) {
        (Some(make), Some(model)) => {
            if model.starts_with(&make) {
                Some(model)
            } else {
                Some(format!("{make} {model}"))
            }
        }
        (Some(make), None) => Some(make),
        (None, Some(model)) => Some(model),
        (None, None) => None,
    }
}

/// One EXIF text field, read raw — not `display_value`, which
/// renders ASCII values quoted (`"Canon"`) and would store the
/// quotes. The first ASCII string, lossy-decoded, NULs stripped,
/// trimmed; empty strings read as absent.
fn exif_text_field(exif: &exif::Exif, tag: exif::Tag) -> Option<String> {
    let field = exif.get_field(tag, exif::In::PRIMARY)?;
    let exif::Value::Ascii(parts) = &field.value else {
        return None;
    };
    let text = String::from_utf8_lossy(parts.first()?);
    let text = text.trim_matches('\0').trim().to_string();
    if text.is_empty() { None } else { Some(text) }
}

/// EXIF GPS coordinates as decimal degrees (latitude, longitude).
/// Each coordinate is three rationals (degrees, minutes, seconds)
/// with an N/S or E/W reference giving the sign; a coordinate whose
/// components are missing, malformed (zero denominator), or out of
/// range is discarded instead of stored.
fn exif_gps_coords(exif: &exif::Exif) -> (Option<f64>, Option<f64>) {
    (
        exif_gps_decimal(
            exif,
            exif::Tag::GPSLatitude,
            exif::Tag::GPSLatitudeRef,
            GPS_LATITUDE_MAX,
        ),
        exif_gps_decimal(
            exif,
            exif::Tag::GPSLongitude,
            exif::Tag::GPSLongitudeRef,
            GPS_LONGITUDE_MAX,
        ),
    )
}

fn exif_gps_decimal(
    exif: &exif::Exif,
    value_tag: exif::Tag,
    ref_tag: exif::Tag,
    max: f64,
) -> Option<f64> {
    let field = exif.get_field(value_tag, exif::In::PRIMARY)?;
    let exif::Value::Rational(components) = &field.value else {
        return None;
    };
    if components.len() != 3 {
        return None;
    }
    let to_f64 = |rational: &exif::Rational| -> Option<f64> {
        if rational.denom == 0 {
            None
        } else {
            Some(rational.num as f64 / rational.denom as f64)
        }
    };
    let degrees = to_f64(&components[0])?;
    let minutes = to_f64(&components[1])?;
    let seconds = to_f64(&components[2])?;
    let mut decimal = degrees + minutes / GPS_MINUTES_PER_DEGREE + seconds / GPS_SECONDS_PER_DEGREE;
    if let Some(reference) = exif_text_field(exif, ref_tag)
        && (reference == "S" || reference == "W")
    {
        decimal = -decimal;
    }
    if decimal.abs() > max {
        return None;
    }
    Some(decimal)
}

/// Capture date from EXIF, preferring `DateTimeOriginal`.
fn exif_datetime_ms(exif: &exif::Exif) -> Option<i64> {
    for tag in [exif::Tag::DateTimeOriginal, exif::Tag::DateTime] {
        if let Some(text) = exif_text_field(exif, tag)
            && let Some(ms) = parse_exif_datetime(text.trim())
        {
            return Some(ms);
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

/// Audio tags + duration + embedded cover art, read-only (`lofty`).
/// Any parse failure yields empty metadata; a corrupt audio file
/// must not fail its upload.
pub fn extract_audio_metadata(bytes: &[u8]) -> FileMetadata {
    use lofty::probe::Probe;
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
                return FileMetadata::default();
            }
        },
        Err(err) => {
            tracing::debug!(error = %err, "no usable audio metadata");
            return FileMetadata::default();
        }
    };
    audio_metadata_from_tagged(&tagged)
}

/// Same extraction from a file on disk (item 2.8): `Probe::open`
/// seeks, so tags that live at end-of-file (ID3v1, trailing tags)
/// are found without reading the whole file into memory. The
/// finalize path uses this for audio after the 8 KiB sniff, which
/// cannot see past its own window.
pub fn extract_audio_metadata_from_path(path: &Path) -> FileMetadata {
    use lofty::probe::Probe;
    let tagged = match Probe::open(path) {
        Ok(probe) => match probe.guess_file_type() {
            Ok(probe) => match probe.read() {
                Ok(tagged) => tagged,
                Err(err) => {
                    tracing::debug!(error = %err, "no usable audio metadata");
                    return FileMetadata::default();
                }
            },
            Err(err) => {
                tracing::debug!(error = %err, "no usable audio metadata");
                return FileMetadata::default();
            }
        },
        Err(err) => {
            tracing::debug!(error = %err, "no usable audio metadata");
            return FileMetadata::default();
        }
    };
    audio_metadata_from_tagged(&tagged)
}

/// Tags + duration + artwork from one parsed audio file. Shared by
/// the in-memory path (sniff / job bytes) and the on-disk path
/// (finalize re-extraction), so the two never drift apart.
fn audio_metadata_from_tagged(tagged: &lofty::file::TaggedFile) -> FileMetadata {
    use lofty::file::{AudioFile, TaggedFileExt};
    use lofty::tag::Accessor;
    // `primary_tag` is the file type's primary tag type (ID3v2 for
    // MP3): a file carrying *only* an ID3v1 tag — the common case
    // for tags at end-of-file — has no primary tag, so fall back to
    // the first tag present rather than reading no tags at all.
    // When both exist the primary tag still wins.
    let (title, artist, album, genre, track_no, artwork) =
        match tagged.primary_tag().or_else(|| tagged.first_tag()) {
            Some(tag) => (
                tag.title().map(|value| value.to_string()),
                tag.artist().map(|value| value.to_string()),
                tag.album().map(|value| value.to_string()),
                tag.genre().map(|value| value.to_string()),
                tag.track(),
                pick_audio_artwork(tag),
            ),
            None => (None, None, None, None, None, None),
        };
    FileMetadata {
        duration_secs: Some(tagged.properties().duration().as_secs_f64()),
        title,
        artist,
        album,
        genre,
        track_no,
        artwork,
        ..FileMetadata::default()
    }
}

/// Embedded cover art, if any: the front cover is preferred, else
/// the first picture with non-empty data. Artwork above
/// [`AUDIO_ARTWORK_MAX_BYTES`] is skipped (logged, never fatal) —
/// a huge embedded image must not fail the upload or exhaust the
/// thumbnail decoder.
fn pick_audio_artwork(tag: &lofty::tag::Tag) -> Option<Vec<u8>> {
    use lofty::picture::PictureType;
    let pictures = tag.pictures();
    let picture = pictures
        .iter()
        .find(|picture| picture.pic_type() == PictureType::CoverFront)
        .or_else(|| pictures.iter().find(|picture| !picture.data().is_empty()))
        .filter(|picture| !picture.data().is_empty())?;
    if picture.data().len() > AUDIO_ARTWORK_MAX_BYTES {
        tracing::debug!(
            bytes = picture.data().len(),
            "audio artwork over cap, skipped"
        );
        return None;
    }
    Some(picture.data().to_vec())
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
        genre: metadata.genre.clone(),
        title: metadata.title.clone(),
        track_no: metadata.track_no.map(i64::from),
        date_taken: metadata.date_taken_ms,
        has_gps: metadata.has_gps,
        gps_latitude: metadata.gps_latitude,
        gps_longitude: metadata.gps_longitude,
        orientation: metadata.orientation.map(i64::from),
        camera: metadata.camera.clone(),
        codec: metadata.codec.clone(),
        // Embedded artwork of either kind (audio cover, item 2.4;
        // video cover art, item 2.3) marks the file as having a
        // poster source: the thumbnails job decodes it, and the file
        // DTO serves `thumbnail_url` for it.
        has_artwork: metadata.artwork.is_some() || metadata.video_cover_art.is_some(),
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

    /// File ids with a thumbnail directory on disk (Phase 2 item
    /// 2.6: the orphan sweep's input). Only directory entries are
    /// returned; a missing thumbnail root reads as empty, and a
    /// stray non-directory entry is skipped, never deleted — only a
    /// directory whose id has no `files` row is an orphan.
    pub async fn list_file_ids(&self) -> AppResult<Vec<String>> {
        let mut entries = match tokio::fs::read_dir(&self.root).await {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(err.into()),
        };
        let mut ids = Vec::new();
        while let Some(entry) = entries.next_entry().await? {
            let Ok(file_type) = entry.file_type().await else {
                continue;
            };
            if !file_type.is_dir() {
                continue;
            }
            if let Some(name) = entry.file_name().to_str() {
                ids.push(name.to_string());
            }
        }
        Ok(ids)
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

/// Generate all thumbnail sizes (256 px grid + 512 px desktop grid +
/// 1280 px lightbox, FR-D4 / FL-07) from one decode each. Returns
/// `(size_px, png_bytes)` pairs. The sizes come from the single
/// [`THUMBNAIL_SIZES_PX`] list in `config.rs` — the thumbnails job
/// and the thumbnail endpoint allowlist read the same list, so a new
/// size is added in exactly one place.
pub fn generate_thumbnails(bytes: &[u8]) -> AppResult<Vec<(u32, Vec<u8>)>> {
    let mut out = Vec::with_capacity(THUMBNAIL_SIZES_PX.len());
    for size_px in THUMBNAIL_SIZES_PX {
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
    use crate::config::{THUMBNAIL_GRID_LARGE_PX, THUMBNAIL_GRID_PX, THUMBNAIL_LIGHTBOX_PX};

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

    /// A minimal valid MP4: `ftyp` + `moov` (`mvhd` v0, timescale
    /// 1000, duration 5000 ticks = 5 s) + one `trak` (`tkhd` v0,
    /// 640x360) + `mdia/minf/stbl/stsd` naming `avc1`. Built with the
    /// same box layout as `video::tests` (duplicated: the two test
    /// modules cannot share fixtures).
    fn test_mp4_bytes() -> Vec<u8> {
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

    /// MP3 fixture: silent MPEG-1 Layer III frames (128 kbps,
    /// 44.1 kHz, 417 bytes each) + a 128-byte ID3v1 tag at
    /// end-of-file. The file is longer than the 8 KiB sniff, so the
    /// tag sits past the finalize sniff window (item 2.8).
    fn test_mp3_with_id3v1_bytes() -> Vec<u8> {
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
    fn test_mp3_with_artwork_bytes() -> Vec<u8> {
        let png = test_png_bytes();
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

    /// Splice a TIFF payload into a JPEG as an APP1 Exif segment
    /// after SOI (decoders skip APP1, so the image stays decodable).
    fn jpeg_with_exif(tiff: &[u8]) -> Vec<u8> {
        let jpeg = test_jpeg_bytes();
        debug_assert_eq!(&jpeg[0..2], &[0xFF, 0xD8]);
        let mut out = Vec::with_capacity(jpeg.len() + tiff.len() + 10);
        out.extend_from_slice(&jpeg[0..2]);
        let length = u16::try_from(2 + 6 + tiff.len()).expect("EXIF segment fits");
        out.extend_from_slice(&[0xFF, 0xE1]);
        out.extend_from_slice(&length.to_be_bytes());
        out.extend_from_slice(b"Exif\0\0");
        out.extend_from_slice(tiff);
        out.extend_from_slice(&jpeg[2..]);
        out
    }

    /// A minimal little-endian TIFF: IFD0 with Orientation 6, Make
    /// `Canon`, Model `EOS 5D Mark IV`, DateTime `2026:01:02
    /// 03:04:05`, and a GPSInfo pointer to a GPS IFD with
    /// 37°46'30"N, 122°25'10"W.
    fn test_exif_tiff() -> Vec<u8> {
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
        // Data area: Make, Model, DateTime, then the GPS IFD.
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
        tiff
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

        // Video metadata now parses from the container (Phase 2
        // item 2.2): duration, dimensions and codec, not NULLs.
        let metadata = extract_metadata(&mp4, &detect(&mp4, "clip.mp4"));
        assert_eq!(metadata.duration_secs, Some(5.0));
        assert_eq!(metadata.width, Some(640));
        assert_eq!(metadata.height, Some(360));
        assert_eq!(metadata.codec.as_deref(), Some("avc1"));
    }

    /// A minimal audio-only MP4: `ftyp` with the given major brand +
    /// `moov` with one `trak` (`mdia/hdlr` = `soun`). The item 7a
    /// regression fixture: the same audio container with the three
    /// major brands an `.m4a` encoder may write (`M4A`, `isom`,
    /// `mp42`).
    fn test_m4a_bytes(major_brand: &[u8; 4]) -> Vec<u8> {
        fn push_box(out: &mut Vec<u8>, fourcc: &[u8; 4], body: &[u8]) {
            let size = u32::try_from(8 + body.len()).expect("fixture box fits in u32");
            out.extend_from_slice(&size.to_be_bytes());
            out.extend_from_slice(fourcc);
            out.extend_from_slice(body);
        }
        let mut hdlr = Vec::new();
        hdlr.extend_from_slice(&[0, 0, 0, 0]); // version/flags
        hdlr.extend_from_slice(&[0, 0, 0, 0]); // pre_defined
        hdlr.extend_from_slice(b"soun");
        let mut mdia_body = Vec::new();
        push_box(&mut mdia_body, b"hdlr", &hdlr);
        let mut trak_body = Vec::new();
        push_box(&mut trak_body, b"mdia", &mdia_body);
        let mut moov_body = Vec::new();
        push_box(&mut moov_body, b"trak", &trak_body);
        let mut out = Vec::new();
        let mut ftyp_body = Vec::new();
        ftyp_body.extend_from_slice(major_brand);
        ftyp_body.extend_from_slice(&0x200u32.to_be_bytes());
        ftyp_body.extend_from_slice(major_brand);
        push_box(&mut out, b"ftyp", &ftyp_body);
        push_box(&mut out, b"moov", &moov_body);
        out
    }

    #[test]
    fn m4a_with_any_major_brand_classifies_as_audio() {
        // Item 7a regression: `infer` matches `isom` / `mp42` as
        // video before the audio matchers, so without the
        // track-content fix two of the three files land in Video.
        for brand in [b"M4A ", b"isom", b"mp42"] {
            let detection = detect(&test_m4a_bytes(brand), "song.m4a");
            assert_eq!(
                detection.category,
                FileCategory::Audio,
                "audio-only container with major brand {brand:?} must be audio"
            );
            assert_eq!(
                detection.detected_mime.as_deref(),
                Some("audio/mp4"),
                "detected MIME must be the canonical audio/mp4, not video/mp4 or audio/m4a"
            );
        }
        // Track content beats the extension: the same bytes with a
        // video track are video even when named `.m4a`.
        let mut video_m4a = test_m4a_bytes(b"isom");
        // The fixture has exactly one `soun` handler fourcc; a video
        // track is the same shape with `vide`.
        let soun = video_m4a
            .windows(4)
            .position(|window| window == b"soun")
            .expect("fixture must contain soun");
        video_m4a[soun..soun + 4].copy_from_slice(b"vide");
        let detection = detect(&video_m4a, "song.m4a");
        assert_eq!(detection.category, FileCategory::Video);
        assert_eq!(detection.detected_mime.as_deref(), Some("video/mp4"));
        // No track information (ftyp only — the `moov` sits past the
        // sniff window): the extension decides — `.m4a` is audio,
        // `.mp4` keeps `infer`'s video answer.
        let mut ftyp_only = test_m4a_bytes(b"isom");
        // The `ftyp` box is exactly 20 bytes (8 header + 12 body);
        // truncating there drops the whole `moov`.
        ftyp_only.truncate(20);
        let detection = detect(&ftyp_only, "song.m4a");
        assert_eq!(detection.category, FileCategory::Audio);
        let detection = detect(&ftyp_only, "clip.mp4");
        assert_eq!(detection.category, FileCategory::Video);
    }

    #[test]
    fn image_exif_orientation_camera_and_gps_parse() {
        let jpeg = jpeg_with_exif(&test_exif_tiff());
        let metadata = extract_image_metadata(&jpeg);
        assert_eq!(metadata.width, Some(TEST_IMAGE_WIDTH));
        assert_eq!(metadata.height, Some(TEST_IMAGE_HEIGHT));
        assert_eq!(metadata.orientation, Some(6));
        assert_eq!(metadata.camera.as_deref(), Some("Canon EOS 5D Mark IV"));
        assert_eq!(
            metadata.date_taken_ms,
            parse_exif_datetime("2026:01:02 03:04:05")
        );
        assert!(metadata.has_gps);
        let latitude = metadata.gps_latitude.expect("latitude must parse");
        assert!(
            (latitude - 37.775).abs() < 0.000_001,
            "latitude {latitude} should be 37.775"
        );
        let longitude = metadata.gps_longitude.expect("longitude must parse");
        assert!(
            (longitude - -122.419_444).abs() < 0.000_001,
            "longitude {longitude} should be -122.419444"
        );
    }

    #[test]
    fn image_exif_camera_collapses_duplicated_make() {
        // Model already starting with Make stores the Model alone:
        // a minimal TIFF with Make "Canon", Model "Canon EOS 5D".
        let mut minimal = Vec::new();
        minimal.extend_from_slice(b"II*\0");
        minimal.extend_from_slice(&8u32.to_le_bytes());
        minimal.extend_from_slice(&2u16.to_le_bytes()); // 2 entries
        // Make "Canon" (offset 8+2+24+4 = 38), Model "Canon EOS 5D".
        minimal.extend_from_slice(&0x010Fu16.to_le_bytes());
        minimal.extend_from_slice(&2u16.to_le_bytes());
        minimal.extend_from_slice(&6u32.to_le_bytes());
        minimal.extend_from_slice(&38u32.to_le_bytes());
        minimal.extend_from_slice(&0x0110u16.to_le_bytes());
        minimal.extend_from_slice(&2u16.to_le_bytes());
        minimal.extend_from_slice(&13u32.to_le_bytes());
        minimal.extend_from_slice(&44u32.to_le_bytes());
        minimal.extend_from_slice(&0u32.to_le_bytes());
        minimal.extend_from_slice(b"Canon\0");
        minimal.extend_from_slice(b"Canon EOS 5D\0");
        let mut reader = Cursor::new(minimal);
        let exif = exif::Reader::new()
            .read_from_container(&mut reader)
            .expect("minimal TIFF must parse");
        assert_eq!(exif_camera(&exif).as_deref(), Some("Canon EOS 5D"));
    }

    #[test]
    fn audio_tags_past_the_sniff_need_the_full_file() {
        // Item 2.8 regression (mechanism): the ID3v1 tag lives at
        // end-of-file, past the 8 KiB sniff — the truncated buffer
        // sees no title/artist, the full file on disk does.
        let mp3 = test_mp3_with_id3v1_bytes();
        assert!(mp3.len() > MEDIA_SNIFF_BYTES);
        let detection = detect(&mp3, "song.mp3");
        assert_eq!(detection.category, FileCategory::Audio);
        let sniffed = extract_metadata(&mp3[..MEDIA_SNIFF_BYTES], &detection);
        assert_eq!(sniffed.title, None);
        assert_eq!(sniffed.artist, None);

        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system time")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("od-media-test-{nanos}"));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("song.mp3");
        std::fs::write(&path, &mp3).expect("write fixture");
        let full = extract_audio_metadata_from_path(&path);
        assert_eq!(full.title.as_deref(), Some("Test Song"));
        assert_eq!(full.artist.as_deref(), Some("Test Artist"));
        assert!(full.duration_secs.is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn audio_artwork_extracts_front_cover() {
        let mp3 = test_mp3_with_artwork_bytes();
        let metadata = extract_audio_metadata(&mp3);
        let artwork = metadata.artwork.expect("artwork must extract");
        let decoded = image::load_from_memory(&artwork).expect("artwork decodes");
        assert_eq!((decoded.width(), decoded.height()), (4, 3));
    }

    #[test]
    fn audio_artwork_over_cap_is_skipped() {
        use lofty::picture::{MimeType, Picture, PictureType};
        use lofty::tag::{Tag, TagType};
        let mut tag = Tag::new(TagType::Id3v2);
        let oversized = vec![0u8; AUDIO_ARTWORK_MAX_BYTES + 1];
        let picture = Picture::unchecked(oversized)
            .pic_type(PictureType::CoverFront)
            .mime_type(MimeType::Png)
            .build();
        tag.push_picture(picture);
        assert_eq!(pick_audio_artwork(&tag), None);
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
    fn thumbnails_are_generated_at_all_configured_sizes() {
        let png = test_png_bytes();
        let thumbnails = generate_thumbnails(&png).expect("thumbnails must generate");
        assert_eq!(thumbnails.len(), THUMBNAIL_SIZES_PX.len());
        assert_eq!(thumbnails[0].0, THUMBNAIL_GRID_PX);
        assert_eq!(thumbnails[1].0, THUMBNAIL_GRID_LARGE_PX);
        assert_eq!(thumbnails[2].0, THUMBNAIL_LIGHTBOX_PX);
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
