//! Pure-Rust video metadata parser (Phase 2 item 2.2, decision D-07:
//! no ffprobe, no external binary dependency — see COMPLIANCE.md §8).
//!
//! Two container formats, both parsed over `&[u8]` with strict bounds
//! checks: a truncated or hostile file yields empty metadata, never a
//! panic and never an upload failure.
//!
//! - ISOBMFF (MP4/MOV): walk top-level boxes → `moov/mvhd`
//!   (timescale + duration) → `moov/trak/tkhd` (16.16 fixed-point
//!   dimensions) → `moov/trak/mdia/minf/stbl/stsd` (first sample-entry
//!   fourcc, stored verbatim as the codec, e.g. `avc1`).
//! - Matroska/WebM (EBML): `Segment/Info` (`TimestampScale` +
//!   `Duration`) and `Segment/Tracks` (first video `TrackEntry`:
//!   `CodecID` + `Video` `PixelWidth`/`PixelHeight`).
//!
//! `moov` normally sits at the end of an MP4 (unless faststart), so
//! the 8 KiB finalize sniff usually cannot see it — the jobs' full-
//! bytes `classify_and_store` is the real extraction path, and this
//! parser failing gracefully on truncated input is expected there.
//!
//! Cover art (Phase 2 item 2.3) is the embedded still image, when the
//! container carries one — ISOBMFF `moov/udta/meta/ilst/covr/data`
//! (with a `moov/meta` fallback) and Matroska `Segment/Attachments`
//! (`AttachedFile`/`FileData`). What this module deliberately does
//! NOT do is decode a video frame: turning an H.264/VP9/AV1 keyframe
//! into pixels needs a native codec library, which the pure-Rust
//! constraint (D-07) forbids — see [`extract_video_cover_art`].
//! A video without embedded cover art therefore gets no poster;
//! no frame is ever fabricated.

use crate::config::AUDIO_ARTWORK_MAX_BYTES;

/// Video metadata: duration + dimensions + codec, each optional —
/// a file that parses halfway still contributes what was found.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct VideoMetadata {
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub duration_secs: Option<f64>,
    pub codec: Option<String>,
}

/// Extract video metadata from whole-file bytes. ISOBMFF is tried
/// first; Matroska/WebM second (a file cannot be both, so an ISOBMFF
/// `moov` — even a partial one — settles the format). Never panics.
pub fn extract_video_metadata(bytes: &[u8]) -> VideoMetadata {
    if let Some(parsed) = parse_isobmff(bytes) {
        return parsed;
    }
    parse_matroska(bytes)
}

/// Extract embedded cover art from whole-file bytes (Phase 2 item
/// 2.3): the container's still image, when one is embedded — MP4
/// `covr` or a Matroska attached picture. Returns the raw image
/// bytes (JPEG/PNG/…, magic-checked), or `None` when the container
/// carries no usable cover art. Never panics; a truncated file
/// yields `None`.
///
/// What this is NOT: frame decoding. Extracting a poster from an
/// actual video frame means locating a keyframe sample (`stbl`
/// sample tables + `mdat` offsets for MP4, `Cluster`/`BlockGroup`
/// for Matroska), then decoding H.264/VP9/AV1/HEVC bitstream data
/// into pixels — a codec, not a container walk. No pure-Rust
/// decoder for those codecs is in the dependency tree, and adding a
/// native decoder (or an ffprobe sidecar) would break decision D-07
/// (pure-Rust, no external binary dependency). So videos without
/// embedded cover art get no poster: the endpoint 404s, exactly as
/// it does for any file with no thumbnail, and no synthetic frame
/// is ever invented. A future approach would need a decoder crate
/// (e.g. a pure-Rust H.264 decoder, if one matures enough to
/// depend on) or a revisited D-07 allowing a sidecar — either way
/// it is a new decision, not a gap in this item.
pub fn extract_video_cover_art(bytes: &[u8]) -> Option<Vec<u8>> {
    extract_isobmff_cover_art(bytes).or_else(|| extract_matroska_cover_art(bytes))
}

/// Which track kinds a container carries (review-fix item 7a): the
/// `.m4a` disambiguation signal. A file is audio when it carries
/// audio tracks and no video track, whatever its `ftyp` major brand
/// says (`infer` matches `isom` / `mp42` as video first).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ContainerTracks {
    pub has_video: bool,
    pub has_audio: bool,
}

/// Track kinds present in the container, from the bytes available.
/// ISOBMFF first (`moov/trak/mdia/hdlr`), Matroska/WebM second
/// (`Segment/Tracks/TrackEntry/TrackType`). Never panics; a
/// truncated file (e.g. the 8 KiB finalize sniff, whose `moov`
/// usually sits past the window) yields no tracks, and the caller
/// falls back to the filename extension.
pub fn container_tracks(bytes: &[u8]) -> ContainerTracks {
    let tracks = isobmff_tracks(bytes);
    if tracks.has_video || tracks.has_audio {
        return tracks;
    }
    matroska_tracks(bytes)
}

/// ISOBMFF box fourcc for the handler reference box.
const BOX_HDLR: &[u8; 4] = b"hdlr";
/// `hdlr` handler-type offset: version/flags (4) + pre_defined (4).
const HDLR_HANDLER_TYPE_OFFSET: usize = 8;
/// `hdlr` handler type for a video track (ISO/IEC 14496-12).
const HDLR_VIDEO: &[u8; 4] = b"vide";
/// `hdlr` handler type for an audio track (ISO/IEC 14496-12).
const HDLR_AUDIO: &[u8; 4] = b"soun";

/// ISOBMFF track kinds: every `trak` under `moov` contributes its
/// `mdia/hdlr` handler type. A `trak` without an `hdlr` contributes
/// nothing (the caller then falls back to the extension).
fn isobmff_tracks(bytes: &[u8]) -> ContainerTracks {
    let Some(moov) = find_child(bytes, BOX_MOOV) else {
        return ContainerTracks::default();
    };
    let mut tracks = ContainerTracks::default();
    let mut rest = moov;
    while let Some((fourcc, body, next)) = read_box(rest) {
        if &fourcc == BOX_TRAK
            && let Some(mdia) = find_child(body, BOX_MDIA)
            && let Some(hdlr) = find_child(mdia, BOX_HDLR)
            && let Some(handler) = hdlr.get(HDLR_HANDLER_TYPE_OFFSET..HDLR_HANDLER_TYPE_OFFSET + 4)
        {
            if handler == HDLR_VIDEO {
                tracks.has_video = true;
            } else if handler == HDLR_AUDIO {
                tracks.has_audio = true;
            }
        }
        rest = next;
    }
    tracks
}

/// `TrackType` value for audio (EBML spec: 1 = video, 2 = audio).
const EBML_TRACK_TYPE_AUDIO: u64 = 2;

/// Matroska/WebM track kinds: every `TrackEntry` under
/// `Segment/Tracks` contributes its `TrackType`.
fn matroska_tracks(bytes: &[u8]) -> ContainerTracks {
    let mut tracks = ContainerTracks::default();
    let mut rest = bytes;
    let mut segment: Option<&[u8]> = None;
    while let Some((id, payload, next)) = read_element(rest) {
        if id == EBML_ID_SEGMENT {
            segment = Some(payload);
            break;
        }
        rest = next;
    }
    let Some(segment) = segment else {
        return tracks;
    };
    let mut rest = segment;
    while let Some((id, payload, next)) = read_element(rest) {
        if id == EBML_ID_TRACKS {
            let mut inner = payload;
            while let Some((id, payload, next)) = read_element(inner) {
                if id == EBML_ID_TRACK_ENTRY {
                    let mut entry = payload;
                    while let Some((id, payload, next)) = read_element(entry) {
                        if id == EBML_ID_TRACK_TYPE {
                            match read_uint(payload) {
                                Some(value) if value == EBML_TRACK_TYPE_VIDEO => {
                                    tracks.has_video = true;
                                }
                                Some(value) if value == EBML_TRACK_TYPE_AUDIO => {
                                    tracks.has_audio = true;
                                }
                                _ => {}
                            }
                        }
                        entry = next;
                    }
                }
                inner = next;
            }
        }
        rest = next;
    }
    tracks
}

/// Accept one embedded-art payload as cover art: under the shared
/// embedded-artwork cap and recognisably an image (magic-first — a
/// `covr`/`FileData` payload whose bytes are not an image is never
/// stored as a poster). The caller decodes it again with the
/// thumbnail decompression-bomb caps before storing, so this is a
/// cheap shape check, not the decode itself.
fn check_cover_art(payload: &[u8]) -> Option<Vec<u8>> {
    if payload.is_empty() || payload.len() > AUDIO_ARTWORK_MAX_BYTES {
        return None;
    }
    let is_image = infer::get(payload)
        .map(|kind| kind.mime_type().starts_with("image/"))
        .unwrap_or(false);
    if is_image {
        Some(payload.to_vec())
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// ISOBMFF cover art (`covr`)
// ---------------------------------------------------------------------------

/// ISOBMFF box fourccs for the cover-art path
/// (`moov/udta/meta/ilst/covr/data`).
const BOX_UDTA: &[u8; 4] = b"udta";
const BOX_META: &[u8; 4] = b"meta";
const BOX_ILST: &[u8; 4] = b"ilst";
const BOX_COVR: &[u8; 4] = b"covr";
const BOX_DATA: &[u8; 4] = b"data";
/// `meta` box version/flags prefix before its child boxes.
const META_HEADER_LEN: usize = 4;
/// `data` box payload offset: version/flags (4) + type (4) + locale (4).
const DATA_PAYLOAD_OFFSET: usize = 12;

/// ISOBMFF cover art: `moov/udta/meta/ilst/covr/data`, with a
/// `moov/meta` fallback for files that put `meta` directly under
/// `moov`. The `data` type indicator (13 = JPEG, 14 = PNG, …) is
/// not trusted — the payload's magic decides (see
/// [`check_cover_art`]).
fn extract_isobmff_cover_art(bytes: &[u8]) -> Option<Vec<u8>> {
    let moov = find_child(bytes, BOX_MOOV)?;
    let meta = find_child(moov, BOX_UDTA)
        .and_then(|udta| find_child(udta, BOX_META))
        .or_else(|| find_child(moov, BOX_META))?;
    let meta_children = meta.get(META_HEADER_LEN..)?;
    let ilst = find_child(meta_children, BOX_ILST)?;
    let covr = find_child(ilst, BOX_COVR)?;
    let data = find_child(covr, BOX_DATA)?;
    let payload = data.get(DATA_PAYLOAD_OFFSET..)?;
    check_cover_art(payload)
}

// ---------------------------------------------------------------------------
// Matroska / WebM cover art (attached pictures)
// ---------------------------------------------------------------------------

/// EBML element IDs for `Attachments` (Matroska attached pictures).
const EBML_ID_ATTACHMENTS: u64 = 0x1941_A469;
const EBML_ID_ATTACHED_FILE: u64 = 0x61A7;
const EBML_ID_FILE_MIME_TYPE: u64 = 0x4660;
const EBML_ID_FILE_DATA: u64 = 0x465C;

/// Matroska cover art: the first attached file whose bytes are an
/// image. A file declaring an `image/*` MIME wins; an unlabelled
/// file still counts when its magic is an image, and a mislabelled
/// first file never hides a good second one.
fn extract_matroska_cover_art(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut rest = bytes;
    let mut segment: Option<&[u8]> = None;
    while let Some((id, payload, next)) = read_element(rest) {
        if id == EBML_ID_SEGMENT {
            segment = Some(payload);
            break;
        }
        rest = next;
    }
    let segment = segment?;
    let mut rest = segment;
    while let Some((id, payload, next)) = read_element(rest) {
        if id == EBML_ID_ATTACHMENTS {
            return parse_attachments(payload);
        }
        rest = next;
    }
    None
}

/// Attached pictures inside one `Attachments` element.
fn parse_attachments(data: &[u8]) -> Option<Vec<u8>> {
    let mut fallback: Option<Vec<u8>> = None;
    let mut rest = data;
    while let Some((id, payload, next)) = read_element(rest) {
        if id == EBML_ID_ATTACHED_FILE {
            let (mime, file_data) = parse_attached_file(payload);
            if let Some(file_data) = file_data
                && let Some(art) = check_cover_art(file_data)
            {
                if mime
                    .as_deref()
                    .is_some_and(|mime| mime.starts_with("image/"))
                {
                    return Some(art);
                }
                if fallback.is_none() {
                    fallback = Some(art);
                }
            }
        }
        rest = next;
    }
    fallback
}

/// One `AttachedFile`: its declared MIME type (if any) and its
/// `FileData` payload (if any). Other children are ignored.
fn parse_attached_file(data: &[u8]) -> (Option<String>, Option<&[u8]>) {
    let mut mime: Option<String> = None;
    let mut file_data: Option<&[u8]> = None;
    let mut rest = data;
    while let Some((id, payload, next)) = read_element(rest) {
        match id {
            EBML_ID_FILE_MIME_TYPE => {
                mime = std::str::from_utf8(payload)
                    .ok()
                    .map(str::trim)
                    .filter(|text| !text.is_empty())
                    .map(str::to_string);
            }
            EBML_ID_FILE_DATA => {
                file_data = Some(payload);
            }
            _ => {}
        }
        rest = next;
    }
    (mime, file_data)
}

// ---------------------------------------------------------------------------
// ISOBMFF
// ---------------------------------------------------------------------------

/// ISOBMFF box fourccs, as byte strings.
const BOX_MOOV: &[u8; 4] = b"moov";
const BOX_MVHD: &[u8; 4] = b"mvhd";
const BOX_TRAK: &[u8; 4] = b"trak";
const BOX_TKHD: &[u8; 4] = b"tkhd";
const BOX_MDIA: &[u8; 4] = b"mdia";
const BOX_MINF: &[u8; 4] = b"minf";
const BOX_STBL: &[u8; 4] = b"stbl";
const BOX_STSD: &[u8; 4] = b"stsd";

/// Size of a plain box header (u32 size + fourcc).
const BOX_HEADER_LEN: usize = 8;
/// Size of a `largesize` box header (u32 size == 1 + u64 largesize).
const BOX_LARGE_HEADER_LEN: usize = 16;

/// Split the box at the start of `data` into (fourcc, body, rest).
/// `None` when the slice does not start with a well-formed box
/// (too short, or a size smaller than its own header). A size that
/// runs past the end of the slice is *clamped*, not rejected: a file
/// cut off mid-`moov` still yields the `mvhd` bytes that are
/// physically present, and every field read below is bounds-checked
/// anyway, so the clamp can never read out of bounds.
fn read_box(data: &[u8]) -> Option<([u8; 4], &[u8], &[u8])> {
    if data.len() < BOX_HEADER_LEN {
        return None;
    }
    let size = u32::from_be_bytes(data[0..4].try_into().ok()?) as usize;
    let fourcc: [u8; 4] = data[4..8].try_into().ok()?;
    let (header_len, total_len) = if size == 1 {
        // `largesize`: the real size is the u64 after the header.
        if data.len() < BOX_LARGE_HEADER_LEN {
            return None;
        }
        let large = u64::from_be_bytes(data[8..16].try_into().ok()?) as usize;
        (BOX_LARGE_HEADER_LEN, large)
    } else if size == 0 {
        // Size 0 means "to end of file" (top-level only, by spec).
        (BOX_HEADER_LEN, data.len())
    } else {
        (BOX_HEADER_LEN, size)
    };
    if total_len < header_len {
        return None;
    }
    let total_len = total_len.min(data.len());
    Some((fourcc, &data[header_len..total_len], &data[total_len..]))
}

/// Body of the first direct child box with the given fourcc, walking
/// siblings in order. `None` when absent or when a malformed sibling
/// stops the walk (graceful, not an error).
fn find_child<'a>(body: &'a [u8], want: &[u8; 4]) -> Option<&'a [u8]> {
    let mut rest = body;
    while !rest.is_empty() {
        let (fourcc, child_body, next) = read_box(rest)?;
        if &fourcc == want {
            return Some(child_body);
        }
        rest = next;
    }
    None
}

/// Bounds-checked big-endian reads (box bodies are big-endian).
fn u32_at(data: &[u8], offset: usize) -> Option<u32> {
    data.get(offset..offset + 4)?
        .try_into()
        .ok()
        .map(u32::from_be_bytes)
}

/// Bounds-checked big-endian u64 read.
fn u64_at(data: &[u8], offset: usize) -> Option<u64> {
    data.get(offset..offset + 8)?
        .try_into()
        .ok()
        .map(u64::from_be_bytes)
}

/// Parse an ISOBMFF file. `Some` when a `moov` box was found (even
/// if its children are missing — the file is MP4, so EBML must not
/// be tried on it); `None` when no `moov` exists.
fn parse_isobmff(bytes: &[u8]) -> Option<VideoMetadata> {
    let moov = find_child(bytes, BOX_MOOV)?;
    let mut out = VideoMetadata::default();
    if let Some(mvhd) = find_child(moov, BOX_MVHD) {
        out.duration_secs = parse_mvhd(mvhd);
    }
    if let Some(trak) = find_child(moov, BOX_TRAK) {
        if let Some(tkhd) = find_child(trak, BOX_TKHD) {
            (out.width, out.height) = parse_tkhd(tkhd);
        }
        if let Some(mdia) = find_child(trak, BOX_MDIA)
            && let Some(minf) = find_child(mdia, BOX_MINF)
            && let Some(stbl) = find_child(minf, BOX_STBL)
            && let Some(stsd) = find_child(stbl, BOX_STSD)
        {
            out.codec = parse_stsd(stsd);
        }
    }
    Some(out)
}

/// `mvhd` duration: version 0 stores u32 timescale at body+12 and
/// u32 duration at body+16; version 1 stores u32 timescale at
/// body+20 and u64 duration at body+24. A zero timescale (or an
/// unknown version) yields no duration rather than a divide-by-zero.
fn parse_mvhd(body: &[u8]) -> Option<f64> {
    if body.len() < 4 {
        return None;
    }
    let (timescale, duration) = match body[0] {
        0 => (u32_at(body, 12)? as u64, u32_at(body, 16)? as u64),
        1 => (u32_at(body, 20)? as u64, u64_at(body, 24)?),
        _ => return None,
    };
    if timescale == 0 {
        return None;
    }
    Some(duration as f64 / timescale as f64)
}

/// `tkhd` dimensions: 16.16 fixed-point width/height. Version 0
/// stores them at body+76/+80; version 1 at body+88/+92 (the v1
/// creation/modification/duration fields are 8 bytes, not 4). A zero
/// integer part is not a dimension — it yields `None`.
fn parse_tkhd(body: &[u8]) -> (Option<u32>, Option<u32>) {
    if body.len() < 4 {
        return (None, None);
    }
    let (width_offset, height_offset) = match body[0] {
        0 => (76, 80),
        1 => (88, 92),
        _ => return (None, None),
    };
    (
        u32_at(body, width_offset).and_then(fixed16_to_u32),
        u32_at(body, height_offset).and_then(fixed16_to_u32),
    )
}

/// Integer part of a 16.16 fixed-point value; zero maps to `None`.
fn fixed16_to_u32(raw: u32) -> Option<u32> {
    let integer = raw >> 16;
    if integer == 0 { None } else { Some(integer) }
}

/// `stsd` codec: the first sample entry's fourcc, stored verbatim
/// (`avc1`, `hev1`, `vp09`, `av01`, …). Non-ASCII fourccs are not
/// codecs — they yield `None`.
fn parse_stsd(body: &[u8]) -> Option<String> {
    // Full-box header (4) + entry count (4); the first entry starts
    // at body+8 as a box whose type is the codec fourcc.
    if body.len() < 8 || u32_at(body, 4).is_none_or(|count| count == 0) {
        return None;
    }
    let (fourcc, _, _) = read_box(&body[8..])?;
    let text = std::str::from_utf8(&fourcc).ok()?;
    if text.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
        Some(text.to_string())
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// Matroska / WebM (EBML)
// ---------------------------------------------------------------------------

/// EBML element IDs (kept with their marker bits, as read).
const EBML_ID_SEGMENT: u64 = 0x1853_8067;
const EBML_ID_INFO: u64 = 0x1549_A966;
const EBML_ID_TIMESTAMP_SCALE: u64 = 0x002A_D7B1;
const EBML_ID_DURATION: u64 = 0x4489;
const EBML_ID_TRACKS: u64 = 0x1654_AE6B;
const EBML_ID_TRACK_ENTRY: u64 = 0xAE;
const EBML_ID_TRACK_TYPE: u64 = 0x83;
const EBML_ID_CODEC_ID: u64 = 0x86;
const EBML_ID_VIDEO: u64 = 0xE0;
const EBML_ID_PIXEL_WIDTH: u64 = 0xB0;
const EBML_ID_PIXEL_HEIGHT: u64 = 0xBA;
/// `TrackType` value for video (EBML spec: 1 = video, 2 = audio).
const EBML_TRACK_TYPE_VIDEO: u64 = 1;
/// Default `TimestampScale` in nanoseconds (EBML spec).
const EBML_DEFAULT_TIMESTAMP_SCALE_NS: u64 = 1_000_000;
/// Nanoseconds in one second (duration unit conversion).
const NANOS_PER_SECOND: f64 = 1_000_000_000.0;

/// Read an EBML variable-length integer (vint): the leading byte's
/// count of leading zero bits sets the width (1–8 bytes). IDs keep
/// the marker bit; sizes strip it (see [`read_ebml_size`]).
/// Returns (value, bytes consumed), or `None` on truncation.
fn read_vint(data: &[u8], keep_marker: bool) -> Option<(u64, usize)> {
    let first = *data.first()?;
    let width = first.leading_zeros() as usize + 1;
    if width > 8 || data.len() < width {
        return None;
    }
    let mut value: u64 = if keep_marker {
        u64::from(first)
    } else {
        // The marker mask is computed in u16: a width-8 vint has a
        // zero data mask (`0xFF >> 8`), and shifting a u8 by 8 would
        // panic in debug builds.
        u64::from(first & ((0xFFu16 >> width) as u8))
    };
    for byte in &data[1..width] {
        value = (value << 8) | u64::from(*byte);
    }
    Some((value, width))
}

/// Read one EBML element: (id, payload, rest). An all-ones size is
/// the EBML "unknown size": the payload runs to the end of the
/// slice. `None` on truncation or an oversized payload.
fn read_element(data: &[u8]) -> Option<(u64, &[u8], &[u8])> {
    let (id, id_len) = read_vint(data, true)?;
    let rest = &data[id_len..];
    let first = *rest.first()?;
    let width = first.leading_zeros() as usize + 1;
    if width > 8 || rest.len() < width {
        return None;
    }
    // Unknown size: every data bit of the size vint is set (the
    // marker bit itself is not a data bit).
    let data_mask = (0xFFu16 >> width) as u8;
    let unknown = first & data_mask == data_mask && rest[1..width].iter().all(|byte| *byte == 0xFF);
    if unknown {
        return Some((id, &rest[width..], &[]));
    }
    let (size, size_len) = read_vint(rest, false)?;
    let size = size as usize;
    // The payload starts right after the size vint (`size_len`
    // bytes); `width` above is that same vint's width, already
    // consumed by `read_vint`.
    let payload_start = size_len;
    if rest.len() < payload_start || rest.len() - payload_start < size {
        return None;
    }
    Some((
        id,
        &rest[payload_start..payload_start + size],
        &rest[payload_start + size..],
    ))
}

/// Big-endian unsigned integer from an EBML payload (up to 8 bytes).
fn read_uint(payload: &[u8]) -> Option<u64> {
    if payload.is_empty() || payload.len() > 8 {
        return None;
    }
    let mut value: u64 = 0;
    for byte in payload {
        value = (value << 8) | u64::from(*byte);
    }
    Some(value)
}

/// Big-endian float from an EBML payload (4-byte f32 or 8-byte f64).
fn read_float(payload: &[u8]) -> Option<f64> {
    match payload.len() {
        4 => Some(f32::from_be_bytes(payload.try_into().ok()?) as f64),
        8 => Some(f64::from_be_bytes(payload.try_into().ok()?)),
        _ => None,
    }
}

/// Parse a Matroska/WebM file. `Segment` is found by walking
/// top-level elements (skipping the EBML header); `Info` and
/// `Tracks` are its direct children.
fn parse_matroska(bytes: &[u8]) -> VideoMetadata {
    let mut out = VideoMetadata::default();
    let mut rest = bytes;
    let mut segment: Option<&[u8]> = None;
    while let Some((id, payload, next)) = read_element(rest) {
        if id == EBML_ID_SEGMENT {
            segment = Some(payload);
            break;
        }
        rest = next;
    }
    let Some(segment) = segment else {
        return out;
    };
    let mut timescale = EBML_DEFAULT_TIMESTAMP_SCALE_NS;
    let mut rest = segment;
    while let Some((id, payload, next)) = read_element(rest) {
        match id {
            EBML_ID_INFO => {
                let mut inner = payload;
                while let Some((id, payload, next)) = read_element(inner) {
                    match id {
                        EBML_ID_TIMESTAMP_SCALE => {
                            if let Some(value) = read_uint(payload) {
                                timescale = value;
                            }
                        }
                        EBML_ID_DURATION => {
                            if let Some(duration) = read_float(payload)
                                && timescale != 0
                            {
                                out.duration_secs =
                                    Some(duration * timescale as f64 / NANOS_PER_SECOND);
                            }
                        }
                        _ => {}
                    }
                    inner = next;
                }
            }
            EBML_ID_TRACKS => {
                let mut inner = payload;
                while let Some((id, payload, next)) = read_element(inner) {
                    if id == EBML_ID_TRACK_ENTRY
                        && let Some((width, height, codec)) = parse_track_entry(payload)
                    {
                        out.width = width;
                        out.height = height;
                        out.codec = codec;
                        break;
                    }
                    inner = next;
                }
            }
            _ => {}
        }
        rest = next;
    }
    out
}

/// One `TrackEntry`: `Some` for a video track (dimensions + codec,
/// each optional), `None` for any other track type.
fn parse_track_entry(data: &[u8]) -> Option<(Option<u32>, Option<u32>, Option<String>)> {
    let mut is_video = false;
    let mut codec: Option<String> = None;
    let mut width: Option<u32> = None;
    let mut height: Option<u32> = None;
    let mut rest = data;
    while let Some((id, payload, next)) = read_element(rest) {
        match id {
            EBML_ID_TRACK_TYPE => {
                if read_uint(payload) == Some(EBML_TRACK_TYPE_VIDEO) {
                    is_video = true;
                }
            }
            EBML_ID_CODEC_ID => {
                codec = std::str::from_utf8(payload)
                    .ok()
                    .map(str::trim)
                    .filter(|text| !text.is_empty())
                    .map(str::to_string);
            }
            EBML_ID_VIDEO => {
                let mut inner = payload;
                while let Some((id, payload, next)) = read_element(inner) {
                    match id {
                        EBML_ID_PIXEL_WIDTH => {
                            width = read_uint(payload)
                                .and_then(|value| u32::try_from(value).ok())
                                .filter(|value| *value > 0);
                        }
                        EBML_ID_PIXEL_HEIGHT => {
                            height = read_uint(payload)
                                .and_then(|value| u32::try_from(value).ok())
                                .filter(|value| *value > 0);
                        }
                        _ => {}
                    }
                    inner = next;
                }
            }
            _ => {}
        }
        rest = next;
    }
    if is_video {
        Some((width, height, codec))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test-only MP4 timescale (ticks per second).
    const TEST_TIMESCALE: u32 = 1000;
    /// Test-only MP4 duration in timescale ticks (5 seconds).
    const TEST_DURATION_TICKS: u32 = 5000;
    /// Test-only video width in pixels.
    const TEST_WIDTH: u32 = 640;
    /// Test-only video height in pixels.
    const TEST_HEIGHT: u32 = 360;
    /// Test-only video codec fourcc.
    const TEST_CODEC: &str = "avc1";

    /// Append one box (u32 size + fourcc + body) to `out`.
    fn push_box(out: &mut Vec<u8>, fourcc: &[u8; 4], body: &[u8]) {
        let size = u32::try_from(BOX_HEADER_LEN + body.len()).expect("fixture box fits in u32");
        out.extend_from_slice(&size.to_be_bytes());
        out.extend_from_slice(fourcc);
        out.extend_from_slice(body);
    }

    /// A minimal valid MP4: `ftyp` + `moov` (`mvhd` v0 + one `trak`
    /// with `tkhd` v0 + `mdia/minf/stbl/stsd` naming `avc1`).
    fn test_mp4_bytes() -> Vec<u8> {
        test_mp4_bytes_with_udta(None)
    }

    /// A minimal valid MP4, as [`test_mp4_bytes`], plus an optional
    /// `udta` child box inside `moov` (cover-art tests pass a
    /// `meta/ilst/covr` tree here).
    fn test_mp4_bytes_with_udta(udta: Option<&[u8]>) -> Vec<u8> {
        let mut mvhd = Vec::new();
        mvhd.extend_from_slice(&[0, 0, 0, 0]); // version/flags (v0)
        mvhd.extend_from_slice(&0u32.to_be_bytes()); // creation
        mvhd.extend_from_slice(&0u32.to_be_bytes()); // modification
        mvhd.extend_from_slice(&TEST_TIMESCALE.to_be_bytes());
        mvhd.extend_from_slice(&TEST_DURATION_TICKS.to_be_bytes());
        mvhd.extend_from_slice(&0x0001_0000u32.to_be_bytes()); // rate 1.0
        mvhd.extend_from_slice(&0x0100u16.to_be_bytes()); // volume
        mvhd.extend_from_slice(&[0, 0]); // reserved
        mvhd.extend_from_slice(&[0; 8]); // reserved
        mvhd.extend_from_slice(&[0; 36]); // matrix
        mvhd.extend_from_slice(&[0; 24]); // predefined
        mvhd.extend_from_slice(&1u32.to_be_bytes()); // next track id

        let mut tkhd = Vec::new();
        tkhd.extend_from_slice(&[0, 0, 0, 7]); // version/flags (v0, enabled)
        tkhd.extend_from_slice(&0u32.to_be_bytes()); // creation
        tkhd.extend_from_slice(&0u32.to_be_bytes()); // modification
        tkhd.extend_from_slice(&1u32.to_be_bytes()); // track id
        tkhd.extend_from_slice(&0u32.to_be_bytes()); // reserved
        tkhd.extend_from_slice(&TEST_DURATION_TICKS.to_be_bytes()); // duration
        tkhd.extend_from_slice(&[0; 8]); // reserved
        tkhd.extend_from_slice(&0u16.to_be_bytes()); // layer
        tkhd.extend_from_slice(&0u16.to_be_bytes()); // alternate group
        tkhd.extend_from_slice(&0u16.to_be_bytes()); // volume
        tkhd.extend_from_slice(&0u16.to_be_bytes()); // reserved
        tkhd.extend_from_slice(&[0; 36]); // matrix
        tkhd.extend_from_slice(&(TEST_WIDTH << 16).to_be_bytes());
        tkhd.extend_from_slice(&(TEST_HEIGHT << 16).to_be_bytes());

        let mut stsd_entry = Vec::new();
        stsd_entry.extend_from_slice(&[0; 6]); // reserved
        stsd_entry.extend_from_slice(&1u16.to_be_bytes()); // data ref
        stsd_entry.extend_from_slice(&[0; 78]); // sample-entry fields
        let mut stsd_body = Vec::new();
        stsd_body.extend_from_slice(&[0, 0, 0, 0]); // version/flags
        stsd_body.extend_from_slice(&1u32.to_be_bytes()); // entry count
        push_box(&mut stsd_body, b"avc1", &stsd_entry);

        let mut stbl_body = Vec::new();
        push_box(&mut stbl_body, BOX_STSD, &stsd_body);
        let mut minf_body = Vec::new();
        push_box(&mut minf_body, BOX_STBL, &stbl_body);
        let mut mdia_body = Vec::new();
        push_box(&mut mdia_body, BOX_MINF, &minf_body);
        let mut trak_body = Vec::new();
        push_box(&mut trak_body, BOX_TKHD, &tkhd);
        push_box(&mut trak_body, BOX_MDIA, &mdia_body);
        let mut moov_body = Vec::new();
        push_box(&mut moov_body, BOX_MVHD, &mvhd);
        push_box(&mut moov_body, BOX_TRAK, &trak_body);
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
        push_box(&mut out, BOX_MOOV, &moov_body);
        out
    }

    /// A minimal MP4 with the given `ftyp` major brand and one `trak`
    /// per handler type in `handlers` (`b"vide"` / `b"soun"`): each
    /// trak carries an `mdia/hdlr` plus a minimal `minf/stbl/stsd`.
    /// The review-fix item 7a fixture: the same audio-only container
    /// with the three major brands an `.m4a` encoder may write
    /// (`M4A`, `isom`, `mp42`).
    fn test_mp4_with_tracks(major_brand: &[u8; 4], handlers: &[&[u8; 4]]) -> Vec<u8> {
        let mut moov_body = Vec::new();
        for handler in handlers {
            let mut hdlr_body = Vec::new();
            hdlr_body.extend_from_slice(&[0, 0, 0, 0]); // version/flags
            hdlr_body.extend_from_slice(&[0, 0, 0, 0]); // pre_defined
            hdlr_body.extend_from_slice(*handler);
            let mut stsd_entry = Vec::new();
            stsd_entry.extend_from_slice(&[0; 6]);
            stsd_entry.extend_from_slice(&1u16.to_be_bytes());
            stsd_entry.extend_from_slice(&[0; 16]);
            let mut stsd_body = Vec::new();
            stsd_body.extend_from_slice(&[0, 0, 0, 0]);
            stsd_body.extend_from_slice(&1u32.to_be_bytes());
            let entry = if handler == &b"vide" {
                b"avc1"
            } else {
                b"mp4a"
            };
            push_box(&mut stsd_body, entry, &stsd_entry);
            let mut stbl_body = Vec::new();
            push_box(&mut stbl_body, BOX_STSD, &stsd_body);
            let mut minf_body = Vec::new();
            push_box(&mut minf_body, BOX_STBL, &stbl_body);
            let mut mdia_body = Vec::new();
            push_box(&mut mdia_body, BOX_HDLR, &hdlr_body);
            push_box(&mut mdia_body, BOX_MINF, &minf_body);
            let mut trak_body = Vec::new();
            push_box(&mut trak_body, BOX_MDIA, &mdia_body);
            push_box(&mut moov_body, BOX_TRAK, &trak_body);
        }
        let mut out = Vec::new();
        let mut ftyp_body = Vec::new();
        ftyp_body.extend_from_slice(major_brand);
        ftyp_body.extend_from_slice(&0x200u32.to_be_bytes());
        ftyp_body.extend_from_slice(major_brand);
        push_box(&mut out, b"ftyp", &ftyp_body);
        push_box(&mut out, BOX_MOOV, &moov_body);
        out
    }

    #[test]
    fn container_tracks_reads_hdlr_for_each_brand_variant() {
        // Item 7a: an audio-only container is audio whatever major
        // brand the encoder wrote — `M4A` (Apple), `isom` and `mp42`
        // (ffmpeg / recorders) alike.
        for brand in [b"M4A ", b"isom", b"mp42"] {
            let tracks = container_tracks(&test_mp4_with_tracks(brand, &[b"soun"]));
            assert_eq!(
                tracks,
                ContainerTracks {
                    has_video: false,
                    has_audio: true,
                },
                "audio-only track with major brand {brand:?} must be audio"
            );
        }
        // A video track is video even with the same brands.
        let tracks = container_tracks(&test_mp4_with_tracks(b"isom", &[b"vide"]));
        assert_eq!(
            tracks,
            ContainerTracks {
                has_video: true,
                has_audio: false,
            }
        );
        // Mixed containers report both kinds.
        let tracks = container_tracks(&test_mp4_with_tracks(b"isom", &[b"vide", b"soun"]));
        assert_eq!(
            tracks,
            ContainerTracks {
                has_video: true,
                has_audio: true,
            }
        );
        // No `moov` (ftyp only) and no `hdlr` (the legacy fixture)
        // yield no tracks — the caller falls back to the extension.
        assert_eq!(
            container_tracks(&test_mp4_bytes()[..24]),
            ContainerTracks::default()
        );
        assert_eq!(
            container_tracks(&test_mp4_bytes()),
            ContainerTracks::default()
        );
        assert_eq!(container_tracks(&[]), ContainerTracks::default());
    }

    #[test]
    fn mp4_metadata_parses_duration_dimensions_and_codec() {
        let metadata = extract_video_metadata(&test_mp4_bytes());
        assert_eq!(metadata.duration_secs, Some(5.0));
        assert_eq!(metadata.width, Some(TEST_WIDTH));
        assert_eq!(metadata.height, Some(TEST_HEIGHT));
        assert_eq!(metadata.codec.as_deref(), Some(TEST_CODEC));
    }

    #[test]
    fn truncated_and_non_video_inputs_fail_gracefully() {
        // Empty and garbage inputs: no metadata, no panic.
        assert_eq!(extract_video_metadata(&[]), VideoMetadata::default());
        assert_eq!(
            extract_video_metadata(b"not a video file at all"),
            VideoMetadata::default()
        );
        // `ftyp` only (the old stub fixture): no `moov`, no metadata.
        let mut ftyp_only = vec![0u8; 24];
        ftyp_only[0..4].copy_from_slice(&24u32.to_be_bytes());
        ftyp_only[4..8].copy_from_slice(b"ftyp");
        ftyp_only[8..12].copy_from_slice(b"isom");
        assert_eq!(extract_video_metadata(&ftyp_only), VideoMetadata::default());
        // `moov` cut off mid-`trak`: an over-declared box size is
        // clamped to the bytes present, so the `mvhd`/`tkhd` that
        // survived still parse instead of being discarded.
        let full = test_mp4_bytes();
        let cut = &full[..full.len() - 60];
        let metadata = extract_video_metadata(cut);
        assert_eq!(metadata.duration_secs, Some(5.0));
        assert_eq!(metadata.width, Some(TEST_WIDTH));
        assert_eq!(metadata.height, Some(TEST_HEIGHT));
        // Cut inside `mvhd` itself: no duration, no panic.
        let cut = &full[..40];
        assert_eq!(extract_video_metadata(cut), VideoMetadata::default());
    }

    #[test]
    fn mvhd_version_one_reads_64_bit_duration() {
        let mut mvhd = Vec::new();
        mvhd.extend_from_slice(&[1, 0, 0, 0]); // version 1
        mvhd.extend_from_slice(&0u64.to_be_bytes()); // creation
        mvhd.extend_from_slice(&0u64.to_be_bytes()); // modification
        mvhd.extend_from_slice(&TEST_TIMESCALE.to_be_bytes());
        mvhd.extend_from_slice(&10_000u64.to_be_bytes()); // 10 s
        mvhd.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        mvhd.extend_from_slice(&0x0100u16.to_be_bytes());
        mvhd.extend_from_slice(&[0, 0]);
        mvhd.extend_from_slice(&[0; 8]);
        mvhd.extend_from_slice(&[0; 36]);
        mvhd.extend_from_slice(&[0; 24]);
        mvhd.extend_from_slice(&1u32.to_be_bytes());
        let mut moov_body = Vec::new();
        push_box(&mut moov_body, BOX_MVHD, &mvhd);
        let mut out = Vec::new();
        push_box(&mut out, BOX_MOOV, &moov_body);
        assert_eq!(extract_video_metadata(&out).duration_secs, Some(10.0));
    }

    #[test]
    fn zero_timescale_yields_no_duration() {
        let mut mvhd = Vec::new();
        mvhd.extend_from_slice(&[0, 0, 0, 0]);
        mvhd.extend_from_slice(&0u32.to_be_bytes());
        mvhd.extend_from_slice(&0u32.to_be_bytes());
        mvhd.extend_from_slice(&0u32.to_be_bytes()); // timescale 0
        mvhd.extend_from_slice(&TEST_DURATION_TICKS.to_be_bytes());
        let mut moov_body = Vec::new();
        push_box(&mut moov_body, BOX_MVHD, &mvhd);
        let mut out = Vec::new();
        push_box(&mut out, BOX_MOOV, &moov_body);
        assert_eq!(extract_video_metadata(&out).duration_secs, None);
    }

    // --- Matroska fixtures (tiny EBML writer, test-only) ---

    /// Encode an EBML vint size (marker stripped on read): the
    /// smallest width whose data bits fit the value.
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

    /// One EBML element: id bytes + vint size + payload.
    fn ebml_element(id: &[u8], payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(id);
        out.extend_from_slice(&ebml_vint(payload.len() as u64));
        out.extend_from_slice(payload);
        out
    }

    /// Unsigned integer payload, minimal big-endian bytes.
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

    /// A minimal WebM: Segment(Info(TimestampScale, Duration),
    /// Tracks(TrackEntry(video, CodecID, Video 640x360))).
    fn test_webm_bytes() -> Vec<u8> {
        test_webm_bytes_with_attachments(None)
    }

    /// A minimal WebM, as [`test_webm_bytes`], plus an optional
    /// `Attachments` element inside `Segment` (cover-art tests pass
    /// an `AttachedFile` tree here).
    fn test_webm_bytes_with_attachments(attachments: Option<&[u8]>) -> Vec<u8> {
        let mut info = Vec::new();
        info.extend(ebml_element(&[0x2A, 0xD7, 0xB1], &ebml_uint(1_000_000)));
        info.extend(ebml_element(&[0x44, 0x89], &5000.0f64.to_be_bytes()));
        let mut video = Vec::new();
        video.extend(ebml_element(&[0xB0], &ebml_uint(u64::from(TEST_WIDTH))));
        video.extend(ebml_element(&[0xBA], &ebml_uint(u64::from(TEST_HEIGHT))));
        let mut entry = Vec::new();
        entry.extend(ebml_element(&[0x83], &ebml_uint(1))); // video
        entry.extend(ebml_element(&[0x86], b"V_MPEG4/ISO/AVC"));
        entry.extend(ebml_element(&[0xE0], &video));
        let mut tracks = Vec::new();
        tracks.extend(ebml_element(&[0xAE], &entry));
        let mut segment = Vec::new();
        segment.extend(ebml_element(&[0x15, 0x49, 0xA9, 0x66], &info));
        segment.extend(ebml_element(&[0x16, 0x54, 0xAE, 0x6B], &tracks));
        if let Some(attachments) = attachments {
            segment.extend(ebml_element(&[0x19, 0x41, 0xA4, 0x69], attachments));
        }
        let mut out = Vec::new();
        out.extend(ebml_element(&[0x1A, 0x45, 0xDF, 0xA3], &[])); // EBML header
        out.extend(ebml_element(&[0x18, 0x53, 0x80, 0x67], &segment));
        out
    }

    #[test]
    fn matroska_metadata_parses_duration_dimensions_and_codec() {
        let metadata = extract_video_metadata(&test_webm_bytes());
        assert_eq!(metadata.duration_secs, Some(5.0));
        assert_eq!(metadata.width, Some(TEST_WIDTH));
        assert_eq!(metadata.height, Some(TEST_HEIGHT));
        assert_eq!(metadata.codec.as_deref(), Some("V_MPEG4/ISO/AVC"));
    }

    #[test]
    fn matroska_audio_track_is_not_a_video_track() {
        // Same file, but the only track is audio: no dimensions/codec.
        let mut entry = Vec::new();
        entry.extend(ebml_element(&[0x83], &ebml_uint(2))); // audio
        entry.extend(ebml_element(&[0x86], b"A_OPUS"));
        let mut tracks = Vec::new();
        tracks.extend(ebml_element(&[0xAE], &entry));
        let mut segment = Vec::new();
        segment.extend(ebml_element(&[0x16, 0x54, 0xAE, 0x6B], &tracks));
        let mut out = Vec::new();
        out.extend(ebml_element(&[0x18, 0x53, 0x80, 0x67], &segment));
        let metadata = extract_video_metadata(&out);
        assert_eq!(metadata, VideoMetadata::default());
    }

    #[test]
    fn matroska_truncation_fails_gracefully() {
        let full = test_webm_bytes();
        let cut = &full[..full.len() / 2];
        let metadata = extract_video_metadata(cut);
        // No panic; whatever parsed before the cut is what we get.
        assert!(metadata.duration_secs.is_none() || metadata.duration_secs == Some(5.0));
    }

    // --- Cover-art fixtures + tests (Phase 2 item 2.3) ---

    /// A small PNG fixture (4x3), encoded with the `image` crate.
    fn test_png_bytes() -> Vec<u8> {
        /// Fixture PNG width in pixels.
        const PNG_WIDTH: u32 = 4;
        /// Fixture PNG height in pixels.
        const PNG_HEIGHT: u32 = 3;
        let mut pixels = Vec::new();
        for y in 0..PNG_HEIGHT {
            for x in 0..PNG_WIDTH {
                pixels.push((x * 64) as u8);
                pixels.push((y * 64) as u8);
                pixels.push(128u8);
            }
        }
        let image = image::RgbImage::from_raw(PNG_WIDTH, PNG_HEIGHT, pixels)
            .expect("fixture pixels must form an image");
        let dynamic = image::DynamicImage::ImageRgb8(image);
        let mut buf = std::io::Cursor::new(Vec::new());
        dynamic
            .write_to(&mut buf, image::ImageFormat::Png)
            .expect("fixture PNG must encode");
        buf.into_inner()
    }

    /// A `udta` body carrying `meta/ilst/covr/data` with `cover` as
    /// the payload and `data_type` as the `data` type indicator
    /// (13 = JPEG, 14 = PNG — the extractor trusts the magic, not
    /// the indicator, so tests pass both).
    fn covr_udta(cover: &[u8], data_type: u32) -> Vec<u8> {
        let mut data_body = Vec::new();
        data_body.extend_from_slice(&[0, 0, 0, 0]); // version/flags
        data_body.extend_from_slice(&data_type.to_be_bytes());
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

    /// An `Attachments` body with one `AttachedFile` carrying
    /// `payload` as `FileData` and `mime` as `FileMimeType`
    /// (`None` omits the MIME element: magic alone must decide).
    fn attached_file(mime: Option<&str>, payload: &[u8]) -> Vec<u8> {
        let mut file = Vec::new();
        if let Some(mime) = mime {
            file.extend(ebml_element(&[0x46, 0x60], mime.as_bytes()));
        }
        file.extend(ebml_element(&[0x46, 0x5C], payload));
        let mut attachments = Vec::new();
        attachments.extend(ebml_element(&[0x61, 0xA7], &file));
        attachments
    }

    #[test]
    fn mp4_cover_art_extracts_png_from_covr() {
        let png = test_png_bytes();
        let mp4 = test_mp4_bytes_with_udta(Some(&covr_udta(&png, 14)));
        assert_eq!(
            extract_video_cover_art(&mp4).as_deref(),
            Some(png.as_slice())
        );
    }

    #[test]
    fn mp4_without_cover_art_returns_none() {
        assert_eq!(extract_video_cover_art(&test_mp4_bytes()), None);
    }

    #[test]
    fn mp4_cover_art_rejects_non_image_payload() {
        // `data` type 13 claims JPEG, but the bytes are plain text:
        // magic wins over the indicator, so this is not cover art.
        let mp4 = test_mp4_bytes_with_udta(Some(&covr_udta(b"not an image at all, just text", 13)));
        assert_eq!(extract_video_cover_art(&mp4), None);
    }

    #[test]
    fn mp4_cover_art_rejects_oversized_payload() {
        let huge = vec![0u8; AUDIO_ARTWORK_MAX_BYTES + 1];
        let mp4 = test_mp4_bytes_with_udta(Some(&covr_udta(&huge, 14)));
        assert_eq!(extract_video_cover_art(&mp4), None);
    }

    #[test]
    fn matroska_cover_art_extracts_attached_picture() {
        let png = test_png_bytes();
        let webm = test_webm_bytes_with_attachments(Some(&attached_file(Some("image/png"), &png)));
        assert_eq!(
            extract_video_cover_art(&webm).as_deref(),
            Some(png.as_slice())
        );
    }

    #[test]
    fn matroska_attachment_without_mime_uses_magic() {
        let png = test_png_bytes();
        let webm = test_webm_bytes_with_attachments(Some(&attached_file(None, &png)));
        assert_eq!(
            extract_video_cover_art(&webm).as_deref(),
            Some(png.as_slice())
        );
    }

    #[test]
    fn matroska_non_image_attachment_returns_none() {
        let webm = test_webm_bytes_with_attachments(Some(&attached_file(
            Some("text/plain"),
            b"just some lyrics",
        )));
        assert_eq!(extract_video_cover_art(&webm), None);
    }

    #[test]
    fn cover_art_truncation_fails_gracefully() {
        // MP4 cut so the `data` box body is shorter than its
        // 12-byte header: no payload, no panic.
        let png = test_png_bytes();
        let mp4 = test_mp4_bytes_with_udta(Some(&covr_udta(&png, 14)));
        let cut = &mp4[..mp4.len() - png.len() - 4];
        assert_eq!(extract_video_cover_art(cut), None);
        // WebM cut in half: the Segment itself is truncated.
        let webm = test_webm_bytes_with_attachments(Some(&attached_file(Some("image/png"), &png)));
        let cut = &webm[..webm.len() / 2];
        assert_eq!(extract_video_cover_art(cut), None);
        assert_eq!(extract_video_cover_art(&[]), None);
    }
}
