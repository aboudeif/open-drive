//! Frontend constants (doc 02 NFR-C1, NFR-C4).
//!
//! Every numeric value the UI uses lives here, named, with units.
//! Values that mirror the server config (`crates/core/src/config.rs`)
//! are marked MIRROR: the server remains authoritative and enforces them;
//! the frontend copy is a UX-only hint (validation ranges, thumbnail URL
//! parameters, the multipart-vs-tus routing threshold). There is no
//! `GET /api/v1/config` endpoint to read them from (see NEED N1 in
//! `crates/frontend/README.md`); until one exists the mirror is the only
//! way to keep the UI from hardcoding literals in components.
//! A bare numeric literal in a component is a §6 violation.

/// API base path, relative to the same origin (NFR-C3: no hardcoded host).
/// The server serves the UI and the API from one origin (doc 03 §1).
pub const API_BASE: &str = "/api/v1";

/// Default page size for cursor-paginated listings (MIRROR of core
/// `PAGE_SIZE_DEFAULT`, doc 02 FR-F8).
pub const PAGE_SIZE_DEFAULT: u32 = 100;

/// Debounce delay in milliseconds before a search keystroke triggers a
/// `GET /api/v1/search` request.
pub const SEARCH_DEBOUNCE_MS: u64 = 300;

/// Minimum search-query length in characters before a request is sent.
pub const SEARCH_MIN_CHARS: usize = 1;

/// localStorage key for the persisted in-progress tus uploads
/// (Phase 2, item 2.1): a JSON array of upload-manager records
/// (upload id/URL, file identity, target folder, server offset).
/// Ungated (unlike the locale/theme keys): the pure upload-manager
/// module references the key name in its docs/tests on the host too,
/// and a `&str` constant is harmless off wasm.
pub const UPLOAD_SESSIONS_STORAGE_KEY: &str = "open-drive-uploads";

/// Delay in milliseconds between polls that mirror live tus progress
/// into an upload entry (doc 02 FR-F2: progress comes from the real
/// tus `progress` signal in `tus.rs`, never simulated; the poll only
/// copies that signal into the rendered entry).
pub const UPLOAD_PROGRESS_POLL_INTERVAL_MS: u64 = 100;

/// Delay in milliseconds between checks of the pause flag while a tus
/// upload is paused (Phase 2, item 2.1). The paused driver sleeps in
/// this loop instead of busy-waiting; the current chunk always
/// finishes first, so a pause takes effect at the next chunk boundary.
pub const TUS_PAUSE_POLL_INTERVAL_MS: u64 = 200;

/// Maximum characters in a comment body (MIRROR of core
/// `COMMENT_MAX_CHARS`, doc 02 D5 approved: 2000).
pub const COMMENT_MAX_CHARS: usize = 2000;

/// Maximum file/folder name length in characters (MIRROR of core
/// `MAX_NAME_CHARS`, doc 02 FR-F1).
pub const MAX_NAME_CHARS: usize = 255;

/// Minimum password length in characters (MIRROR of core
/// `PASSWORD_MIN_CHARS`, doc 02 FR-A1).
pub const PASSWORD_MIN_CHARS: usize = 8;

/// Maximum password length in characters (MIRROR of core
/// `PASSWORD_MAX_CHARS`).
pub const PASSWORD_MAX_CHARS: usize = 128;

/// Small-file (single-request multipart) upload cap in bytes (MIRROR of
/// core `SMALL_UPLOAD_MAX_BYTES`, doc 02 FR-F2). Files at or below this
/// size use multipart; larger files use tus. The server enforces the cap
/// (413); a 413 from multipart falls back to tus.
pub const SMALL_UPLOAD_MAX_BYTES: u64 = 100 * 1024 * 1024;

/// tus chunk size in bytes for `PATCH` requests (8 MiB). One chunk is held
/// in memory at a time (doc 02 NFR-P2).
pub const TUS_CHUNK_BYTES: usize = 8 * 1024 * 1024;

/// Maximum tus attempts per chunk (creation + each `PATCH`) before the
/// upload is reported failed. Retries re-read the offset with `HEAD`
/// first, so a retried chunk never double-writes.
pub const TUS_MAX_ATTEMPTS: u32 = 5;

/// Base delay in milliseconds for tus retry backoff (exponential).
pub const TUS_RETRY_BASE_DELAY_MS: u64 = 1000;

/// Maximum exponent for tus retry backoff: the delay multiplier is
/// `1 << attempts` capped at `1 << TUS_RETRY_MAX_EXPONENT`, so the
/// backoff never grows past `TUS_RETRY_BASE_DELAY_MS * 32` (before the
/// separate `TUS_RETRY_MAX_DELAY_MS` ceiling).
pub const TUS_RETRY_MAX_EXPONENT: u32 = 5;

/// Ceiling in milliseconds for tus retry backoff.
pub const TUS_RETRY_MAX_DELAY_MS: u64 = 30_000;

/// Delay in milliseconds between polls while waiting for a finished tus
/// upload to be promoted to a durable file.
pub const TUS_COMPLETION_POLL_INTERVAL_MS: u64 = 500;

/// Maximum completion polls before giving up waiting for promotion.
pub const TUS_COMPLETION_POLL_ATTEMPTS: u32 = 20;

/// Thumbnail width/height in pixels for grid/gallery tiles (FL-07:
/// 512 px — the mockups' tiles render larger than 256 px, and 256 px
/// thumbnails looked blurry). MIRROR of core `THUMBNAIL_SIZES_PX`'s
/// 512 entry (doc 02 FR-D4); the 256 px variant is
/// [`THUMBNAIL_REFERENCE_PX`].
pub const THUMBNAIL_GRID_PX: u32 = 512;

/// Thumbnail width/height in pixels the server's DTO reference
/// carries (`files/{id}/thumbnail?size=256`, core
/// `THUMBNAIL_GRID_PX`). Also the size for rendered boxes provably
/// ≤ 256 px (track thumbs, persistent-player art). The grid size is
/// [`THUMBNAIL_GRID_PX`] (512 px, FL-07).
pub const THUMBNAIL_REFERENCE_PX: u32 = 256;

/// Thumbnail width/height in pixels for the lightbox view (MIRROR of core
/// `THUMBNAIL_LIGHTBOX_PX`, doc 02 FR-D4). The lightbox image is a
/// separate, larger image than the grid thumbnail (doc 02 FR-D3).
pub const THUMBNAIL_LIGHTBOX_PX: u32 = 1280;

/// Minimum horizontal swipe distance in pixels that moves the lightbox
/// to the previous/next image (doc 02 FR-D3).
pub const LIGHTBOX_SWIPE_THRESHOLD_PX: i32 = 50;

/// Minimum horizontal swipe distance in pixels that cancels (or
/// dismisses, when finished) an upload row (FL-53: swipe-to-cancel,
/// like on mobile). Same scale as the lightbox swipe threshold.
pub const UPLOAD_SWIPE_CANCEL_THRESHOLD_PX: i32 = 50;

/// How long the `?select=` highlight ring stays on its target
/// (FL-03) before clearing itself; any user interaction clears it
/// sooner via `clear_select_highlight`.
pub const SELECT_HIGHLIGHT_MS: u64 = 2_500;

/// Maximum bytes of a text preview rendered inline (FL-04). Larger
/// text files show the start of the file up to this cap with a
/// truncation note, never the whole file in the DOM.
pub const PREVIEW_MAX_BYTES: usize = 65_536;

/// Video frame-capture time for client-side session posters (FL-06):
/// capture at 1 second into the video (or 10% of the duration when
/// that is earlier — see [`VIDEO_POSTER_CAPTURE_FRACTION`]). Never
/// t = 0: the first frame is often black.
pub const VIDEO_POSTER_CAPTURE_TIME_SECS: f64 = 1.0;

/// Video frame-capture fraction for client-side session posters
/// (FL-06): capture at 10% of the duration when that is earlier than
/// [`VIDEO_POSTER_CAPTURE_TIME_SECS`].
pub const VIDEO_POSTER_CAPTURE_FRACTION: f64 = 0.10;

/// JPEG quality of a client-side session poster (FL-06): the
/// captured frame is a stand-in preview, not an archival image, so
/// 0.7 keeps the data URL small.
pub const VIDEO_POSTER_JPEG_QUALITY: f64 = 0.7;

/// Minimum height in pixels for the "4K" resolution class (FL-38).
pub const RESOLUTION_4K_MIN_HEIGHT: u32 = 2160;

/// Minimum height in pixels for the "FHD" resolution class (FL-38).
pub const RESOLUTION_FHD_MIN_HEIGHT: u32 = 1080;

/// Minimum height in pixels for the "HD" resolution class (FL-38).
pub const RESOLUTION_HD_MIN_HEIGHT: u32 = 720;

/// JPEG quality slider minimum (MIRROR of core `JPEG_QUALITY_MIN`,
/// doc 02 FR-C6).
pub const JPEG_QUALITY_MIN: u8 = 60;

/// JPEG quality default, Balanced preset (MIRROR of core
/// `JPEG_QUALITY_DEFAULT`, doc 02 FR-C2).
pub const JPEG_QUALITY_DEFAULT: u8 = 85;

/// JPEG quality slider maximum (MIRROR of core `JPEG_QUALITY_MAX`,
/// doc 02 FR-C6).
pub const JPEG_QUALITY_MAX: u8 = 95;

/// JPEG quality range for the Maximum preset (MIRROR of core
/// `JPEG_QUALITY_MAXIMUM_MIN` / `JPEG_QUALITY_MAXIMUM_MAX`, doc 02 FR-C4).
pub const JPEG_QUALITY_MAXIMUM_MIN: u8 = 75;
/// JPEG quality range for the Maximum preset (MIRROR, doc 02 FR-C4).
pub const JPEG_QUALITY_MAXIMUM_MAX: u8 = 80;

/// PNG optimisation level minimum (MIRROR of core `PNG_OPTIMIZATION_MIN`,
/// doc 02 FR-C6).
pub const PNG_LEVEL_MIN: u8 = 0;

/// PNG optimisation level default (MIRROR of core
/// `PNG_OPTIMIZATION_DEFAULT`, doc 02 FR-C2).
pub const PNG_LEVEL_DEFAULT: u8 = 2;

/// PNG optimisation level maximum (MIRROR of core `PNG_OPTIMIZATION_MAX`,
/// doc 02 FR-C6).
pub const PNG_LEVEL_MAX: u8 = 6;

/// PNG optimisation level for the Maximum preset (MIRROR of core
/// `PNG_OPTIMIZATION_MAXIMUM`, doc 02 FR-C4).
pub const PNG_LEVEL_MAXIMUM: u8 = 4;

/// Name of the double-submit CSRF cookie (Phase 1, item 1.9): the
/// server sets it at login; the fetch layer reads it from
/// `document.cookie` and echoes it in `CSRF_HEADER_NAME`.
pub const CSRF_COOKIE_NAME: &str = "open_drive_csrf";

/// Request header carrying the CSRF token (Phase 1, item 1.9).
pub const CSRF_HEADER_NAME: &str = "X-CSRF-Token";

/// localStorage key for the persisted UI locale (not user-facing copy).
/// Only read on wasm32 (`i18n::stored_locale` / `set_locale`), so the
/// definition is gated the same way as its import there.
#[cfg(target_arch = "wasm32")]
pub const LOCALE_STORAGE_KEY: &str = "open-drive-locale";

/// localStorage key for the persisted UI theme (`light` / `dark`).
/// Only read on wasm32 (`theme::stored_theme`), so the definition is
/// gated the same way as its import there.
#[cfg(target_arch = "wasm32")]
pub const THEME_STORAGE_KEY: &str = "open-drive-theme";

// localStorage key for the persisted UI language name (unused; the locale
// code in `LOCALE_STORAGE_KEY` is the single source of truth).
// Kept out on purpose: one key, one home (NFR-C4).

/// Scale factor converting a 0.0–1.0 fraction to a percentage (unit conversion, not a business value).
pub const PERCENT_SCALE: f64 = 100.0;

/// Bytes per kibibyte, used by human-readable size formatting.
pub const BYTES_PER_KIB: u64 = 1024;

/// Bytes per mebibyte, used by human-readable size formatting.
pub const BYTES_PER_MIB: u64 = 1024 * 1024;

/// Bytes per gibibyte, used by human-readable size formatting.
pub const BYTES_PER_GIB: u64 = 1024 * 1024 * 1024;

/// Seconds per minute, used by track-duration formatting.
pub const SECONDS_PER_MINUTE: u64 = 60;

/// Milliseconds in one day (unit conversion, not a business value).
pub const MILLIS_PER_DAY: i64 = 86_400_000;

/// Milliseconds in one hour (unit conversion, not a business value).
pub const MILLIS_PER_HOUR: i64 = 3_600_000;

/// Milliseconds in one minute (unit conversion, not a business value).
pub const MILLIS_PER_MINUTE: i64 = 60_000;

/// Milliseconds in one second (unit conversion, not a business value).
pub const MILLIS_PER_SECOND: i64 = 1_000;

/// Scale for the random part of a client-generated idempotency key
/// (see `tus.rs`): a uniform integer in `[0, 1_000_000_000)`.
pub const IDEMPOTENCY_RANDOM_SCALE: f64 = 1_000_000_000.0;

/// CSS selector for focusable elements inside a dialog, used by the
/// lightbox focus trap (doc 02 FR-D3 / NFR-I1).
pub const FOCUSABLE_SELECTOR: &str =
    "button, [href], input, select, textarea, [tabindex]:not([tabindex=\"-1\"])";

/// Event categories for the Activity page filter chips, mirroring
/// `crates/core/data/event-catalogue.json` (NFR-C5: catalogue data, not
/// inline logic). Order is the display order.
pub const ACTIVITY_CATEGORIES: [&str; 7] = [
    "admin",
    "authentication",
    "comment",
    "file",
    "organisation",
    "sharing",
    "system",
];

/// Share roles, in display order (doc 02 FR-S1).
pub const SHARE_ROLES: [&str; 3] = ["viewer", "editor", "uploader"];

/// Compression presets, in display order (doc 02 FR-C1).
pub const COMPRESSION_PRESETS: [&str; 4] = ["off", "lossless", "balanced", "maximum"];

/// Default compression preset (MIRROR of core `COMPRESSION_PRESET_DEFAULT`,
/// doc 02 FR-C2): the preset a fresh settings page starts on, and the
/// fallback when the server returns no preset.
pub const COMPRESSION_PRESET_DEFAULT: &str = "balanced";

/// Default share role (MIRROR of core `SHARE_ROLE_DEFAULT`, doc 02
/// FR-S1): the role a fresh share dialog starts on.
pub const SHARE_ROLE_DEFAULT: &str = "viewer";

/// Whether to strip metadata on re-encode by default (MIRROR of core
/// `STRIP_METADATA_DEFAULT`, doc 02 FR-C2).
pub const STRIP_METADATA_DEFAULT: bool = true;

/// Volume below which a track counts as muted (the HTML media element
/// never reports exactly `0.0` while fading, so the player treats
/// anything at or below this epsilon as silent).
pub const VOLUME_MUTE_EPSILON: f64 = 0.001;

/// Volume restored when unmuting a track that was muted at (near-)zero
/// volume, so unmute is always audible.
pub const VOLUME_UNMUTE_RESTORE: f64 = 0.75;

/// Previous-track threshold in seconds: pressing Previous while more
/// than this far into a track restarts it instead of going back.
pub const PREV_TRACK_RESTART_THRESHOLD_SECS: f64 = 3.0;

/// Number of bars in the Now Playing waveform (purely decorative
/// pseudo-random heights, not audio data).
pub const WAVEFORM_BAR_COUNT: usize = 36;

/// Delay in milliseconds between polls that check whether a freshly
/// uploaded image's thumbnail is ready (review-fix round, item 1):
/// the thumbnails job runs after promotion, so the gallery re-lists
/// on this cadence until the ready signal flips.
pub const THUMBNAIL_POLL_INTERVAL_MS: u64 = 1500;

/// Maximum thumbnail-readiness polls before the gallery stops
/// re-listing on its own (the item stays visible with its retry
/// affordance instead of polling forever).
pub const THUMBNAIL_POLL_MAX_ATTEMPTS: u32 = 20;

/// Delay in milliseconds after which a finished (Completed /
/// Canceled) upload row clears itself from the uploads panel, so the
/// panel auto-hides when nothing is pending (review-fix round,
/// item 1; ND-12 recommendation). Rows whose thumbnail is still
/// being prepared are not cleared until the thumbnail is ready.
pub const UPLOAD_COMPLETED_AUTO_CLEAR_MS: u64 = 5_000;

/// Maximum avatar image size in bytes (MIRROR of the server's 5 MiB
/// avatar cap, review-fix round item 10).
pub const AVATAR_MAX_BYTES: u64 = 5 * 1024 * 1024;

/// Maximum labels in one classification list (MIRROR of the
/// server's 1–20 validation, review-fix round item 2).
pub const CLASSIFICATION_LIST_MAX_ENTRIES: usize = 20;

/// Maximum characters in one classification label (MIRROR of the
/// server's 1–40 validation, review-fix round item 2).
pub const CLASSIFICATION_LABEL_MAX_CHARS: usize = 40;

/// Default classification labels (frozen API shapes): new uploads
/// default to "Others" (images) / "Other" (videos); a null
/// `classification` on a FileDto means this default.
pub const CLASSIFICATION_DEFAULT_IMAGE: &str = "Others";
pub const CLASSIFICATION_DEFAULT_VIDEO: &str = "Other";

/// Maximum characters in a playlist name (MIRROR of the server's
/// 1–100 validation, review-fix round item 7).
pub const PLAYLIST_NAME_MAX_CHARS: usize = 100;

/// Maximum items in the Recent list shown in empty search
/// (review-fix round item 14; reuses the FL-50 Recent cap).
pub const SEARCH_RECENT_MAX_ITEMS: usize = 20;

/// Playback speeds offered by the custom video player's settings
/// menu (review-fix round item 5): a single source has no quality
/// ladder, so speed is the only real setting.
pub const VIDEO_PLAYBACK_SPEEDS: [f64; 6] = [0.5, 0.75, 1.0, 1.25, 1.5, 2.0];

/// Seek-slider step for the custom video player, in seconds
/// (review-fix round item 5: the reference player's seek granularity).
pub const VIDEO_SEEK_STEP_SECS: &str = "0.1";

/// Seek-slider step for the music player, in seconds.
pub const MUSIC_SEEK_STEP_SECS: &str = "0.5";

/// Volume-slider step for the custom video and music players (0–1 range).
pub const MEDIA_VOLUME_STEP: &str = "0.05";

/// Columns in the custom date-picker calendar grid (review-fix
/// round item 12): one column per weekday.
pub const DATE_PICKER_WEEK_COLUMNS: usize = 7;

/// Minimum waveform bar height in percent of the waveform row.
pub const WAVEFORM_BAR_MIN_HEIGHT_PCT: usize = 28;

/// Step in the pseudo-random waveform height sequence: bar `i` gets
/// height `MIN + ((i * STEP + OFFSET) % RANGE)`.
pub const WAVEFORM_BAR_HEIGHT_STEP: usize = 37;

/// Offset in the pseudo-random waveform height sequence (see
/// [`WAVEFORM_BAR_HEIGHT_STEP`]).
pub const WAVEFORM_BAR_HEIGHT_OFFSET: usize = 19;

/// Range in percent of the pseudo-random waveform height sequence:
/// bar heights span `MIN .. MIN + RANGE` percent.
pub const WAVEFORM_BAR_HEIGHT_RANGE_PCT: usize = 72;
