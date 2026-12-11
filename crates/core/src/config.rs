//! The single authoritative config/defaults module (doc 02 NFR-C4).
//!
//! Every default, limit, timeout and size in the whole project lives here
//! and nowhere else. Business logic, handlers and services MUST read their
//! numbers from this module (via [`Config`] fields or the `pub const`s
//! below) — a numeric literal in business logic is a compliance violation
//! (doc 02 NFR-C1). Constants that are only ever used as defaults for a
//! [`Config`] field are still declared here so the value has exactly one
//! home; the field is what code reads at runtime.
//!
//! Units are stated on every constant. Durations are in seconds unless the
//! name says otherwise (`_MS` = milliseconds, `_DAYS` = days). Sizes are
//! in bytes unless the name says otherwise (`_KIB`/`_MIB`, `_PX` = pixels,
//! `_CHARS` = characters).

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use crate::error::AppError;

/// Prefix for every environment variable read by [`Config::from_env`].
pub const ENV_PREFIX: &str = "OPEN_DRIVE_";

// ---------------------------------------------------------------------------
// Server / networking
// ---------------------------------------------------------------------------

/// Default bind address (loopback only; expose via a reverse proxy, FR-O2).
pub const DEFAULT_HOST: &str = "127.0.0.1";

/// Default HTTP port.
pub const DEFAULT_PORT: u16 = 3000;

/// Default public base URL used to build share links and signed URLs
/// (FR-O2). Overridden by `OPEN_DRIVE_PUBLIC_URL` behind a proxy.
pub const DEFAULT_PUBLIC_URL: &str = "http://127.0.0.1:3000";

/// Default log filter (`tracing_subscriber` `EnvFilter` syntax).
pub const DEFAULT_LOG_LEVEL: &str = "info";

/// Default request timeout in seconds for a single HTTP request.
pub const HTTP_REQUEST_TIMEOUT_SECS: u64 = 60;

// ---------------------------------------------------------------------------
// Paths / storage
// ---------------------------------------------------------------------------

/// Default SQLite connection string (SQLite only, FR-O1).
pub const DEFAULT_DATABASE_URL: &str = "sqlite://data/open-drive.db";

/// Default blob-store root directory (content-addressed, local fs).
pub const DEFAULT_BLOB_ROOT: &str = "data/blobs";

/// Default staging directory for in-progress tus uploads (FR-F3).
/// Staging is separate from the blob store; promotion happens on finish.
pub const DEFAULT_STAGING_DIR: &str = "data/staging";

/// Default directory the server serves the built frontend from.
/// The server starts fine when it does not exist yet (Stream 7 builds it).
pub const DEFAULT_FRONTEND_DIST_DIR: &str = "crates/frontend/dist";

// ---------------------------------------------------------------------------
// Database
// ---------------------------------------------------------------------------

/// SQLite `busy_timeout` in seconds (WAL mode, doc 03 §2.3).
pub const DB_BUSY_TIMEOUT_SECS: u64 = 5;

/// Maximum pooled SQLite connections. SQLite has a single writer, so a
/// small pool is deliberate; background jobs share it (doc 03 risk R5).
pub const DB_MAX_CONNECTIONS: u32 = 5;

/// Connections in the dedicated migration pool (`Db::connect`): exactly
/// one, so migrations — including the pre-migration backup — run on a
/// single connection that never serves application traffic.
pub const DB_MIGRATION_MAX_CONNECTIONS: u32 = 1;

/// Subdirectory of the database file's parent directory where
/// pre-migration backups are written (migration 0023; FR-O3). The
/// directory is created on demand by the backup step.
pub const DB_BACKUP_DIR_NAME: &str = "backups";

/// Filename prefix for pre-migration backups: the full name is
/// `<prefix><epoch-ms>.db`, so backups sort chronologically and never
/// collide with each other.
pub const DB_BACKUP_FILE_PREFIX: &str = "pre-migration-";

/// Filename suffix for pre-migration backups (a SQLite database file).
pub const DB_BACKUP_FILE_SUFFIX: &str = ".db";

// ---------------------------------------------------------------------------
// Pagination (FR-F8, FR-E1)
// ---------------------------------------------------------------------------

/// Default page size for cursor-paginated listings.
pub const PAGE_SIZE_DEFAULT: u32 = 100;

/// Maximum page size for cursor-paginated listings; larger values are
/// clamped to this, never rejected (Google Drive convention, doc 00 §(c)).
pub const PAGE_SIZE_MAX: u32 = 1000;

// ---------------------------------------------------------------------------
// API vocabulary (node kinds, checksum algorithm)
// ---------------------------------------------------------------------------

/// The `kind` value of a file node in API responses.
pub const NODE_KIND_FILE: &str = "file";

/// The `kind` value of a folder node in API responses.
pub const NODE_KIND_FOLDER: &str = "folder";

/// The hash algorithm reported in `checksum_algorithm` for a file's
/// content checksum (BLAKE3, the content address of the blob store).
pub const CHECKSUM_ALGORITHM: &str = "blake3";

// ---------------------------------------------------------------------------
// Names
// ---------------------------------------------------------------------------

/// Maximum file or folder name length in characters (FR-F1).
/// Implementation choice: 255 characters, the common filesystem limit.
pub const MAX_NAME_CHARS: usize = 255;

/// Maximum email address length in characters (RFC 5321: 254).
pub const EMAIL_MAX_CHARS: usize = 254;

/// Maximum display-name length in characters.
/// Implementation choice: 100 — long enough for a full name, short
/// enough to bound storage and rendering.
pub const DISPLAY_NAME_MAX_CHARS: usize = 100;

/// Display-name fallback when a registering user gives no name: the
/// local part of their email address, or this when there is none.
pub const DISPLAY_NAME_FALLBACK: &str = "user";

/// Maximum API-key display-name length in characters.
/// Implementation choice: 100, same bound as display names.
pub const API_KEY_NAME_MAX_CHARS: usize = 100;

/// Safety bound on the number of ancestor folders walked when
/// checking whether a folder lies inside an API key's root folder
/// (FR-E3). This bounds the walk only; folder nesting itself is
/// unlimited (FR-F1). (Stream 3's `FILE_PATH_MAX_DEPTH` bounds the
/// same walk for path snapshots; this one bounds the auth check.)
pub const FOLDER_MAX_DEPTH: u32 = 128;

/// Maximum folder depth created by ONE folder upload (FL-35): the
/// number of path segments of a `webkitRelativePath` that may become
/// folders. 64 levels — the same bound as the path-snapshot walk
/// (`FILE_PATH_MAX_DEPTH`) — above any real picked folder tree, and it
/// bounds a pathological relative path.
pub const FOLDER_UPLOAD_MAX_DEPTH: u32 = 64;

/// Name of the per-user root folder, created on first use when the user
/// has no top-level folder yet (FR-F1). The frontend hides the root
/// folder; this is a data default, not UI copy.
pub const ROOT_FOLDER_NAME: &str = "Drive";

// ---------------------------------------------------------------------------
// Comments (doc 02 decision D5)
// ---------------------------------------------------------------------------

/// Maximum comment body length in characters.
pub const COMMENT_MAX_CHARS: usize = 2000;

// ---------------------------------------------------------------------------
// Versioning (doc 02 decision D2: keep the last 10 versions)
// ---------------------------------------------------------------------------

/// Number of recent versions kept per file. Older versions are pruned by
/// the `prune_versions` background job (FR-V3).
pub const VERSION_RETENTION_COUNT: u32 = 10;

/// Alternate retention bound in days (30 days, from the literature cited
/// in doc 00 §(b)). Recorded here for a future "whichever is hit first"
/// rule (D2 option (c)); the MVP enforces the count rule only.
pub const VERSION_RETENTION_DAYS: u64 = 30;

/// Days a trashed file is kept before permanent deletion becomes allowed
/// (FR-F6). Implementation choice: same 30-day window as version retention.
pub const TRASH_RETENTION_DAYS: u64 = 30;

/// Maximum item ids one bulk trash request may carry (FL-23
/// "final look"). Implementation choice: 100 — a bulk restore/delete
/// is one request per item internally, so the cap bounds one
/// request's work while staying far above any real multi-select.
pub const TRASH_BULK_MAX_IDS: usize = 100;

/// Maximum items one auto-purge run permanently deletes (FL-25
/// "final look"). Implementation choice: 1000 — a run purges one
/// bounded batch; the hourly sweep picks up the rest on the next
/// tick instead of one unbounded sweep.
pub const TRASH_PURGE_MAX_ITEMS_PER_RUN: usize = 1000;

/// Maximum rename attempts when resolving a restore name collision
/// (FL-24 "final look"): `"name (restored)"`, `"name (restored 2)"`,
/// … — after this many taken names the restore fails with a
/// conflict instead of looping forever.
pub const RESTORE_NAME_MAX_ATTEMPTS: u32 = 100;

/// Maximum total size in bytes of one multi-select ZIP download
/// (FL-26 "final look"). Implementation choice: 5 GiB — large enough
/// for a real multi-file selection, small enough to bound one
/// request's temp disk and build time. Larger selections are
/// rejected with a validation error, never built.
pub const DOWNLOAD_ZIP_MAX_TOTAL_BYTES: u64 = 5 * 1024 * 1024 * 1024;

/// Maximum entries (files) in one multi-select ZIP download (FL-26).
/// Implementation choice: 1000 — bounds one request's archive
/// build while staying far above any real multi-select.
pub const DOWNLOAD_ZIP_MAX_ENTRIES: usize = 1000;

/// Maximum node ids one multi-select ZIP request may carry (FL-26).
/// Implementation choice: 1000, the same bound as the entry cap:
/// one selected folder can expand to many entries, so the entry
/// cap — not this one — is the binding limit for folders.
pub const DOWNLOAD_ZIP_MAX_IDS: usize = 1000;

/// Archive filename for a multi-select ZIP download (FL-26).
pub const DOWNLOAD_ZIP_FILENAME: &str = "download.zip";

// ---------------------------------------------------------------------------
// Activity log (doc 02 decision D3)
// ---------------------------------------------------------------------------

/// Days activity events stay online before archival (FR-L7).
pub const ACTIVITY_RETENTION_DAYS: u64 = 180;

// ---------------------------------------------------------------------------
// Compression (FR-C1–C7)
// ---------------------------------------------------------------------------

/// JPEG quality default (Balanced preset, FR-C2).
pub const JPEG_QUALITY_DEFAULT: u8 = 85;

/// Default compression preset for new users (FR-C1). Agrees with the
/// `users.compression_preset` column default in migration 0001.
pub const COMPRESSION_PRESET_DEFAULT: &str = "balanced";

/// JPEG quality slider range (FR-C6).
pub const JPEG_QUALITY_MIN: u8 = 60;
/// JPEG quality slider range (FR-C6).
pub const JPEG_QUALITY_MAX: u8 = 95;

/// JPEG quality range for the Maximum preset (FR-C4).
pub const JPEG_QUALITY_MAXIMUM_MIN: u8 = 75;
/// JPEG quality range for the Maximum preset (FR-C4).
pub const JPEG_QUALITY_MAXIMUM_MAX: u8 = 80;

/// PNG optimisation level default (oxipng `-o 2`, FR-C2).
pub const PNG_OPTIMIZATION_DEFAULT: u8 = 2;

/// PNG optimisation level range (FR-C6).
pub const PNG_OPTIMIZATION_MIN: u8 = 0;
/// PNG optimisation level range (FR-C6).
pub const PNG_OPTIMIZATION_MAX: u8 = 6;

/// PNG optimisation level for the Maximum preset (FR-C4).
pub const PNG_OPTIMIZATION_MAXIMUM: u8 = 4;

/// zstd compression level for generic compressible files (FR-C7).
pub const ZSTD_LEVEL: i32 = 3;

/// Minimum saving (percent) for a compressed copy to be kept (FR-C9).
/// Below this the original is stored and reported as "already optimized".
pub const COMPRESSION_MIN_SAVING_PERCENT: u8 = 2;

/// Default "keep original file" toggle (FR-C6, decision D8: ON in MVP).
pub const KEEP_ORIGINAL_DEFAULT: bool = true;

/// Default "strip metadata on re-encode" toggle (FR-C11).
pub const STRIP_METADATA_DEFAULT: bool = true;

/// Largest single input a compression/thumbnail job will load into
/// memory (FR-C8 cap). Larger versions get an Off report instead of
/// failing the job, and are never loaded at all.
pub const COMPRESSION_MAX_INPUT_BYTES: u64 = 256 * 1024 * 1024;

/// Smallest input `zstd` will consider: below this, generic
/// compression cannot pay for its own framing (FR-C6).
pub const GENERIC_COMPRESS_MIN_BYTES: u64 = 1024;

/// Bytes sniffed for magic-byte detection (`infer`) and for the
/// extension fallback (`mime_guess`) — FR-D2.
pub const MEDIA_SNIFF_BYTES: usize = 8192;

/// Largest embedded artwork kept (Phase 2 items 2.4, 2.3): audio
/// cover art and video cover art share this cap — artwork above it
/// is skipped (logged, never fatal) instead of decoded and stored
/// as thumbnails. 8 MiB is far above any sane cover image
/// and far below the 256 MiB job input cap, so the cap can never make
/// an upload fail for its artwork alone.
pub const AUDIO_ARTWORK_MAX_BYTES: usize = 8 * 1024 * 1024;

/// MIME spellings that name the same format (FR-D2). Magic detection
/// (`infer`) and extension lookup (`mime_guess`) disagree on the
/// spelling for a few formats: `infer` reports the legacy `x-` form
/// while `mime_guess` reports the registered form, so a plain string
/// comparison would flag an honest file as a mismatch. Each group
/// lists equivalent spellings; the first entry is the canonical form.
/// Verified against `infer` 0.22's type table and the mime-db spellings
/// `mime_guess` returns: WAV (`audio/x-wav` vs `audio/wav`), FLAC
/// (`audio/x-flac` vs `audio/flac`), AIFF (`audio/x-aiff` vs
/// `audio/aiff`), M4A (`audio/m4a` vs `audio/mp4`). The MP3 row is
/// defensive: both libraries currently emit `audio/mpeg` for `.mp3`,
/// but `audio/mp3` is a spelling seen in the wild. MP3 and SVG
/// (`image/svg+xml` from both libraries) were checked and need no row
/// beyond this one — `infer` has no SVG matcher, so an SVG is
/// classified by extension alone and never mismatches.
pub const MIME_ALIASES: &[&[&str]] = &[
    &["audio/wav", "audio/x-wav"],
    &["audio/flac", "audio/x-flac"],
    &["audio/aiff", "audio/x-aiff"],
    &["audio/mp4", "audio/m4a"],
    &["audio/mpeg", "audio/mp3"],
];

/// Filename extensions for audio-only MP4 containers (review-fix
/// item 7a): `.m4a` / `.m4b` / `.m4p` carry audio in an MP4
/// container, but `infer` matches major brands `isom` / `mp42` as
/// video first — so the extension is the tiebreaker when the
/// container carries no video track (see `media::detect`).
pub const AUDIO_MP4_EXTENSIONS: &[&str] = &["m4a", "m4b", "m4p"];

/// Default content-classification label for images (review-fix item
/// 2): the label a new image gets at upload finalization, and the
/// fallback when a deleted label held files.
pub const DEFAULT_IMAGE_CLASSIFICATION: &str = "Others";
/// Default content-classification label for videos (review-fix item 2).
pub const DEFAULT_VIDEO_CLASSIFICATION: &str = "Other";

/// Minimum labels in an editable classification list (review-fix item 2).
pub const CLASSIFICATION_LIST_MIN_LABELS: usize = 1;
/// Maximum labels in an editable classification list (review-fix item 2).
pub const CLASSIFICATION_LIST_MAX_LABELS: usize = 20;
/// Maximum characters in one classification label (review-fix item 2).
pub const CLASSIFICATION_LABEL_MAX_CHARS: usize = 40;

/// Maximum avatar upload size in bytes (review-fix item 10):
/// 5 MiB. Env-overridable via `Config::avatar_max_bytes`.
pub const AVATAR_MAX_BYTES: u64 = 5 * 1024 * 1024;

/// Maximum recent uploads returned by the dashboard stats endpoint
/// (review-fix item 10).
pub const DASHBOARD_RECENT_UPLOADS_MAX: usize = 5;
/// Days of upload/download activity the dashboard stats endpoint
/// reports (review-fix item 10).
pub const DASHBOARD_ACTIVITY_DAYS: i64 = 7;

/// Directory under the blob root holding derived thumbnails
/// (`<blob_root>/thumbnails/<file_id>/<size>.png`, FR-D4).
pub const THUMBNAIL_DIR_NAME: &str = "thumbnails";

/// Decoded bytes per pixel (RGBA) used by the decompression-bomb
/// check: `width * height * IMAGE_BYTES_PER_PIXEL_RGBA` must stay
/// under `MAX_DECODED_BYTES` (FR-C12).
pub const IMAGE_BYTES_PER_PIXEL_RGBA: u64 = 4;

// ---------------------------------------------------------------------------
// User settings (Phase 1, item 1.2; decision D-05)
// ---------------------------------------------------------------------------

/// Supported UI locale codes, in picker order. The single server-side
/// list; it mirrors the frontend `available_locales()` picker (NFR-C4:
/// one list per layer, not one per call site). The codes are identifiers,
/// not user-facing strings, so they live here as a constant, not in a
/// locale file.
pub const SUPPORTED_LOCALES: &[&str] = &["en", "ar", "fr", "es", "de", "pt", "tr", "ru", "hi"];

/// Default locale for new users (English, the product default).
pub const LOCALE_DEFAULT: &str = "en";

/// Supported appearance themes. The stored string is the contract with
/// the `users.theme` column (migration 0022).
pub const SUPPORTED_THEMES: &[&str] = &["light", "dark", "system"];

/// Default theme for new users (light — mirrors the frontend
/// `Theme::default`, which is `Light`).
pub const THEME_DEFAULT: &str = "light";

// ---------------------------------------------------------------------------
// Thumbnails / media (FR-D4)
// ---------------------------------------------------------------------------

/// Thumbnail width/height in pixels for the grid view.
pub const THUMBNAIL_GRID_PX: u32 = 256;

/// Thumbnail width/height in pixels for grid tiles at desktop width
/// (FL-07 "final look"): the 256 px grid variant upscales ~1.5–2x
/// into 300–400 px tiles, so grids serve this 512 px variant.
pub const THUMBNAIL_GRID_LARGE_PX: u32 = 512;

/// Thumbnail width/height in pixels for the lightbox view.
pub const THUMBNAIL_LIGHTBOX_PX: u32 = 1280;

/// Every thumbnail size the server generates and serves (FL-07).
/// The single source of truth for thumbnail sizes: the thumbnails
/// job ([`crate::services::media::generate_thumbnails`]) and the
/// thumbnail endpoint allowlist both read this list, never a second
/// hardcoded copy.
pub const THUMBNAIL_SIZES_PX: [u32; 3] = [
    THUMBNAIL_GRID_PX,
    THUMBNAIL_GRID_LARGE_PX,
    THUMBNAIL_LIGHTBOX_PX,
];

/// Most thumbnail directories one `prune_thumbnails` sweep examines
/// (Phase 2 item 2.6): the sweep is bounded per run — a deployment
/// with more thumbnail directories than this is swept over several
/// hourly runs instead of one unbounded scan.
pub const THUMBNAIL_PRUNE_MAX_ENTRIES_PER_RUN: usize = 10_000;

// ---------------------------------------------------------------------------
// Decompression-bomb limits (FR-C12)
// ---------------------------------------------------------------------------

/// Maximum pixels an image may decode to before it is rejected.
/// Implementation choice: 100 megapixels — above any camera in the MVP's
/// target use, below the range where a decode exhausts server memory.
pub const MAX_IMAGE_PIXELS: u64 = 100_000_000;

/// Maximum decoded bytes for any single decoded image.
/// Implementation choice: 512 MiB, matching a 100 MP RGBA decode budget.
pub const MAX_DECODED_BYTES: u64 = 512 * 1024 * 1024;

/// Maximum input bytes for a file handed to text extraction (FR-Q2).
/// Implementation choice: 10 MiB; larger files stay name-searchable only.
pub const TEXT_EXTRACT_INPUT_MAX_BYTES: u64 = 10 * 1024 * 1024;

/// Maximum characters kept from extracted text per file (FR-Q2).
/// Implementation choice: 1,000,000 characters.
pub const TEXT_EXTRACT_CHARS_MAX: usize = 1_000_000;

// ---------------------------------------------------------------------------
// Search (FR-Q1–Q5)
// ---------------------------------------------------------------------------

/// BM25 weight of the `name` column in `bm25(files_fts, 10.0, 1.0)`
/// (FR-Q1: the name is weighted 10x over the content).
pub const SEARCH_NAME_WEIGHT: f64 = 10.0;

/// BM25 weight of the `content` column in `bm25(files_fts, 10.0, 1.0)`
/// (FR-Q1).
pub const SEARCH_CONTENT_WEIGHT: f64 = 1.0;

/// Stored value of `files.search_indexed` when a file's extracted
/// content is in the FTS index (FR-Q2; migration 0004 encoding).
pub const SEARCH_INDEXED_TRUE: i64 = 1;

/// Stored value of `files.search_indexed` when a file's content has
/// not been (successfully) extracted — name-searchable only (FR-Q2).
pub const SEARCH_INDEXED_FALSE: i64 = 0;

/// Maximum tokens in a `snippet()` excerpt (FR-Q1). SQLite clamps
/// snippet tokens to 1–64; 32 is the documented default shape.
pub const SEARCH_SNIPPET_TOKENS: i64 = 32;

/// Opening marker wrapping matched terms in `snippet()` / `highlight()`
/// excerpts (FR-Q1). The frontend escapes the excerpt text and renders
/// these markers as highlighting.
pub const SEARCH_SNIPPET_START_MARK: &str = "<mark>";

/// Closing marker wrapping matched terms in excerpts (FR-Q1).
pub const SEARCH_SNIPPET_END_MARK: &str = "</mark>";

/// Ellipsis marking a truncated excerpt in `snippet()` (FR-Q1).
pub const SEARCH_SNIPPET_ELLIPSIS: &str = "...";

/// Characters of `search_content` returned when a match is name-only
/// and `snippet()` has no content excerpt to show (FR-Q1).
pub const SEARCH_EXCERPT_FALLBACK_CHARS: i64 = 200;

/// Maximum characters of raw user input accepted by the search
/// endpoint (FR-Q3). Longer input is rejected, never silently
/// truncated.
pub const SEARCH_QUERY_MAX_CHARS: usize = 500;

/// Maximum terms a sanitised `MATCH` expression may contain (FR-Q3).
/// Further terms are dropped.
pub const SEARCH_MAX_TERMS: usize = 10;

/// Maximum characters of one search term (FR-Q3). Longer terms are
/// truncated to this length.
pub const SEARCH_MAX_TERM_CHARS: usize = 64;

/// Maximum rows one substring (`LIKE`) fallback arm of a search may
/// return (FL-02 "final look"): the `LIKE '%term%'` scan over
/// `files.name` is bounded like the FTS arm, so a one-letter query
/// cannot return an unbounded name list.
pub const SEARCH_SUBSTRING_MAX_ROWS: i64 = 1000;

/// Maximum folder rows one search may return (FL-27 "final look"):
/// folder-name matches are bounded like the file arms.
pub const SEARCH_FOLDER_MAX_ROWS: i64 = 1000;

/// Extra rows fetched per page to detect a next page (FR-F8).
/// The extra row is never returned. One shared budget for the file
/// listing, the version listing and search.
pub const PAGE_OVERFETCH_ROWS: i64 = 1;

/// Maximum zip entries scanned when extracting one OOXML file (FR-Q2).
/// Implementation choice: 512 — real OOXML documents have far fewer
/// parts; the bound stops a many-entry zip from burning worker time.
pub const SEARCH_OOXML_MAX_ENTRIES: usize = 512;

// ---------------------------------------------------------------------------
// Uploads / tus (FR-F2, FR-E2)
// ---------------------------------------------------------------------------

/// Small-file (single-request multipart) upload cap in bytes.
/// Implementation choice: 100 MiB; larger files must use tus (FR-F2).
pub const SMALL_UPLOAD_MAX_BYTES: u64 = 100 * 1024 * 1024;

/// JSON request-body cap in bytes for API handlers.
/// Implementation choice: 1 MiB; file bytes never travel as JSON.
pub const JSON_BODY_LIMIT_BYTES: usize = 1024 * 1024;

/// Default body limit in bytes for non-upload routes.
/// Implementation choice: 2 MiB (axum's own default, kept explicit).
pub const DEFAULT_BODY_LIMIT_BYTES: usize = 2 * 1024 * 1024;

/// Streaming chunk size in bytes for uploads/downloads (NFR-P2).
/// One chunk at a time is held in memory; 64 KiB is the usual page/pipe
/// size and matches tower-http's ServeDir read buffer.
pub const IO_CHUNK_SIZE_BYTES: usize = 64 * 1024;

/// tus upload-session expiry in seconds (FR-F2, expiration extension).
/// Implementation choice: 24 hours; abandoned uploads are swept after this.
pub const TUS_UPLOAD_EXPIRY_SECS: u64 = 24 * 60 * 60;

/// Maximum total size in bytes of a single tus upload (FR-F2, expiration
/// extension: advertised as `Tus-Max-Size`; a larger declared length is
/// rejected with 413). Implementation choice: 10 GiB — large enough for
/// the multi-GB files the drive promises, small enough to bound a single
/// abandoned staging file.
pub const TUS_MAX_UPLOAD_BYTES: u64 = 10 * 1024 * 1024 * 1024;

/// Maximum length in characters of a tus `Upload-Metadata` header value
/// as stored (FR-F2). Implementation choice: 4096 characters; metadata
/// is key/value pairs (filename, checksum), never file content.
pub const TUS_METADATA_MAX_CHARS: usize = 4096;

/// Overhead allowance in bytes added to the small-upload cap when sizing
/// the multipart body limit (FR-F2): multipart boundaries, field headers
/// and text fields ride on top of the file bytes.
pub const MULTIPART_FORM_OVERHEAD_BYTES: usize = 1024 * 1024;

/// Poll interval in milliseconds when waiting for a per-upload PATCH
/// lock held by another request (tus core, single-node serialisation).
/// Implementation choice: 10 ms — short enough to be invisible, long
/// enough not to spin.
pub const TUS_LOCK_POLL_MS: u64 = 10;

// ---------------------------------------------------------------------------
// Tokens / sessions / rate limits (FR-A4, FR-E3, FR-E4, NFR-S2, NFR-S5)
// ---------------------------------------------------------------------------

/// Upload-JWT lifetime in seconds (FR-E4: 5–15 minutes; default 10).
pub const UPLOAD_JWT_LIFETIME_SECS_DEFAULT: u64 = 10 * 60;
/// Upload-JWT lifetime floor in seconds (FR-E4).
pub const UPLOAD_JWT_LIFETIME_SECS_MIN: u64 = 5 * 60;
/// Upload-JWT lifetime ceiling in seconds (FR-E4).
pub const UPLOAD_JWT_LIFETIME_SECS_MAX: u64 = 15 * 60;

/// Web session expiry in seconds.
/// Implementation choice: 30 days, a common "remember me" window.
pub const SESSION_EXPIRY_SECS_DEFAULT: u64 = 30 * 24 * 60 * 60;

/// Maximum failed login attempts per window before rate limiting (FR-A4).
/// Implementation choice: 5 attempts per 15 minutes (OWASP-style).
pub const AUTH_RATE_LIMIT_MAX_ATTEMPTS: u32 = 5;

/// Rate-limit window for failed logins, in seconds (FR-A4).
pub const AUTH_RATE_LIMIT_WINDOW_SECS: u64 = 15 * 60;

/// Maximum upload creations per user per window (NFR-S5).
/// Implementation choice: 60 per hour — generous for bulk upload, low
/// enough to blunt upload-creation abuse.
pub const UPLOAD_CREATE_RATE_LIMIT_MAX: u32 = 60;

/// Rate-limit window for upload creation, in seconds (NFR-S5).
pub const UPLOAD_CREATE_RATE_LIMIT_WINDOW_SECS: u64 = 60 * 60;

/// Maximum searches per user per window (Phase 1, item 1.10; doc 10
/// §9). Implementation choice: 120 per minute — generous for
/// interactive use (the search box debounces to ~300 ms, so a
/// sustained typist fires far below this), low enough to blunt abuse
/// of the FTS endpoint.
pub const SEARCH_RATE_LIMIT_MAX_ATTEMPTS: u32 = 120;

/// Rate-limit window for searches, in seconds (Phase 1, item 1.10).
pub const SEARCH_RATE_LIMIT_WINDOW_SECS: u64 = 60;

/// Random share-token length in bytes (FR-S2; hex-encoded on the wire).
pub const SHARE_TOKEN_BYTES: usize = 32;

/// Random API-key length in bytes (FR-E3; shown once, stored hashed).
pub const API_KEY_BYTES: usize = 32;

/// Random session-token length in bytes.
pub const SESSION_TOKEN_BYTES: usize = 32;

/// Length in bytes of the salt used for argon2 password hashing.
pub const PASSWORD_SALT_BYTES: usize = 16;

/// Name of the session cookie (FR-A2). The cookie holds only the raw
/// random session token; only its SHA-256 hash is stored server-side.
pub const SESSION_COOKIE_NAME: &str = "open_drive_session";

/// Name of the double-submit CSRF cookie (Phase 1, item 1.9; doc 10
/// §9). The cookie is readable by the frontend (NOT `HttpOnly` — the
/// fetch layer reads it and echoes it in the `CSRF_HEADER_NAME`
/// header); the value is a random token, never a secret. Set at login
/// / registration and refreshed by the CSRF middleware whenever a
/// cookie-authenticated request arrives without one.
pub const CSRF_COOKIE_NAME: &str = "open_drive_csrf";

/// Name of the request header carrying the CSRF token (Phase 1, item
/// 1.9). On a cookie-authenticated state-changing request the value
/// must equal the `CSRF_COOKIE_NAME` cookie; Bearer / API-key
/// authenticated requests never send it.
pub const CSRF_HEADER_NAME: &str = "x-csrf-token";

/// Random CSRF-token length in bytes (Phase 1, item 1.9). The
/// hex-encoded token on the wire is twice this long.
pub const CSRF_TOKEN_BYTES: usize = 32;

/// Lifetime in seconds of a login API JWT (Bearer token issued at
/// login, `kind = "api"`). Implementation choice: 1 hour — short
/// enough that a leaked token expires on its own (it is not revoked
/// on logout; the web session is the revocable credential), long
/// enough for an API client session. Tunable via
/// `OPEN_DRIVE_API_JWT_LIFETIME_SECS`.
pub const API_JWT_LIFETIME_SECS_DEFAULT: u64 = 60 * 60;

/// Maximum registration attempts per window, per client IP (FR-A4 /
/// NFR-S5). Implementation choice: 10 per hour — registration is
/// rarer than login and more abuse-prone (account farming), so the
/// budget is smaller per attempt but the window is longer than login's.
pub const REGISTER_RATE_LIMIT_MAX_ATTEMPTS: u32 = 10;

/// Rate-limit window for registration attempts, in seconds (FR-A4).
pub const REGISTER_RATE_LIMIT_WINDOW_SECS: u64 = 60 * 60;

// ---------------------------------------------------------------------------
// Passwords / argon2 (FR-A1, NFR-S1; OWASP-recommended parameters)
// ---------------------------------------------------------------------------

/// Minimum password length in characters.
/// Implementation choice: 8 characters (OWASP minimum for user-chosen
/// passwords when combined with argon2id and rate limiting).
pub const PASSWORD_MIN_CHARS: usize = 8;

/// Maximum password length in characters (DoS guard on hashing input).
/// Implementation choice: 128 characters.
pub const PASSWORD_MAX_CHARS: usize = 128;

/// argon2id memory cost in KiB (OWASP: 19 MiB for a first-party login).
pub const ARGON2_MEMORY_KIB: u32 = 19_456;

/// argon2id time cost (iterations, OWASP: 2).
pub const ARGON2_ITERATIONS: u32 = 2;

/// argon2id parallelism (OWASP: 1 for a server-side login path).
pub const ARGON2_PARALLELISM: u32 = 1;

/// argon2id output (hash) length in bytes.
pub const ARGON2_OUTPUT_LEN_BYTES: usize = 32;

// ---------------------------------------------------------------------------
// Background jobs (FR-C8, FR-V3, FR-L7)
// ---------------------------------------------------------------------------

/// Maximum attempts for a background job before it is marked failed.
pub const JOB_MAX_ATTEMPTS: u32 = 3;

/// Base retry delay in seconds for a failed background job (Phase 2
/// item 2.7). Implementation choice: 30 s — long enough for a transient
/// fault (a locked file, a slow encode) to clear, short enough that a
/// retry still lands promptly.
pub const JOB_RETRY_BASE_DELAY_SECS: u64 = 30;

/// Exponential backoff multiplier for job retries (Phase 2 item 2.7):
/// each failed attempt doubles the wait (30 s, then 60 s, …), up to
/// [`JOB_RETRY_MAX_DELAY_SECS`].
pub const JOB_RETRY_BACKOFF_MULTIPLIER: u64 = 2;

/// Maximum retry delay in seconds for a failed background job (Phase 2
/// item 2.7). Implementation choice: 30 min — a job that keeps failing
/// is almost certainly broken, not transient, and the dead-letter
/// transition at [`JOB_MAX_ATTEMPTS`] fires long before this cap
/// binds in practice; the cap exists so the delay formula stays
/// bounded for any attempt count.
pub const JOB_RETRY_MAX_DELAY_SECS: u64 = 1800;

/// How often in seconds the job worker polls the `jobs` table for work.
pub const JOB_POLL_INTERVAL_SECS: u64 = 5;

/// How often in seconds the hourly maintenance sweep runs (FR-O1).
/// The first tick fires immediately on startup, so a restart does not
/// wait an hour for the first sweep.
pub const MAINTENANCE_INTERVAL_SECS: u64 = 3600;

/// Default per-job timeout in seconds.
/// Implementation choice: 10 minutes; long enough for a large encode,
/// short enough that a stuck job is noticed and retried.
pub const JOB_TIMEOUT_SECS_DEFAULT: u64 = 10 * 60;

/// Maximum concurrent image-compression encodes (FR-C8 cap).
/// Implementation choice: 2 — mozjpeg is 3–7x slower than libjpeg-turbo
/// (doc 00 §(d)), so encodes are the scarcest CPU resource.
pub const JOB_CONCURRENCY_COMPRESS: usize = 2;

/// Maximum concurrent background jobs of any other kind.
/// Implementation choice: 4.
pub const JOB_CONCURRENCY_DEFAULT: usize = 4;

// ---------------------------------------------------------------------------
// Sharing policy knobs (FR-S5)
// ---------------------------------------------------------------------------

/// Default role for a new share link (FR-S1). Agrees with the
/// `shares.role` column default in migration 0009.
pub const SHARE_ROLE_DEFAULT: &str = "viewer";

/// Default expiry for public share links in days.
/// Implementation choice: 30 days; links are revocable at any time.
pub const SHARE_DEFAULT_EXPIRY_DAYS: u64 = 30;

/// Maximum expiry for a share link in days.
/// Implementation choice: 365 days; "never expires" is an explicit
/// admin decision, not a default.
pub const SHARE_MAX_EXPIRY_DAYS: u64 = 365;

/// Milliseconds in one second (unit conversion, not a business value).
pub const MILLIS_PER_SECOND: i64 = 1000;

/// Milliseconds in one day (unit conversion, not a business value).
pub const MILLIS_PER_DAY: i64 = 86_400_000;

/// Seconds in one day (unit conversion, not a business value).
pub const SECS_PER_DAY: u64 = 86_400;

/// Seconds in one hour (unit conversion, not a business value).
pub const SECS_PER_HOUR: u64 = 3600;

/// Seconds in one minute (unit conversion, not a business value).
pub const SECS_PER_MINUTE: u64 = 60;

/// Maximum share-link label length in characters (FR-S2).
/// Implementation choice: 120 characters — long enough for a
/// descriptive label, short enough to render in a link list.
pub const SHARE_LABEL_MAX_CHARS: usize = 120;

/// Share-session lifetime in seconds (FR-S2 unlock flow).
/// Implementation choice: 1 hour — short-lived (NFR-S2), long enough
/// for a preview/embed session without re-entering the password.
pub const SHARE_SESSION_LIFETIME_SECS: u64 = 3600;

/// Default for the "require a password on editor share links" admin
/// knob (FR-S5). Implementation choice: off by default — an admin
/// enables it explicitly; viewer links are unaffected either way.
pub const SHARE_REQUIRE_PASSWORD_FOR_EDITOR_LINKS_DEFAULT: bool = false;

/// Default directory for archived activity-log exports (FR-L7).
pub const DEFAULT_ACTIVITY_ARCHIVE_DIR: &str = "data/activity-archive";

/// Default: log `file.previewed` for shared files (FR-L10).
pub const LOG_PREVIEW_SHARED_DEFAULT: bool = true;

/// Default: log `file.previewed` for a user's own files (FR-L10).
pub const LOG_PREVIEW_OWN_DEFAULT: bool = false;

/// Maximum rows in one activity-log export (FR-L7).
/// Implementation choice: 100,000 rows — an admin needing more narrows
/// the export filters.
pub const ACTIVITY_EXPORT_MAX_ROWS: u32 = 100_000;

/// Maximum rows archived in a single `archive_log` run (FR-L7).
/// Implementation choice: 50,000 rows — a run archives one bounded
/// batch; the job is re-enqueued while expired rows remain.
pub const ACTIVITY_ARCHIVE_MAX_ROWS_PER_RUN: u32 = 50_000;

/// Maximum folder depth walked when building a file/folder path
/// snapshot for an audit event (FR-L3).
/// Implementation choice: 64 levels — above any real folder tree,
/// and it bounds the walk if the tree ever contains a cycle.
pub const FILE_PATH_MAX_DEPTH: u32 = 64;

// ---------------------------------------------------------------------------
// Quotas
// ---------------------------------------------------------------------------

/// Default per-user storage quota in bytes (FL-57, Abdullah 2026-12-10:
/// there IS a cap, 100 GB by default — confirmed "كويس 100" 22:16 EET).
/// A per-user `users.quota_bytes` value overrides this; NULL means "use
/// this default" (never unlimited). 100 GB here is 100 × 1024³ bytes,
/// following the codebase's binary-size convention
/// ([`DOWNLOAD_ZIP_MAX_TOTAL_BYTES`]); the UI formats it as "100 GB".
/// Overridden by `OPEN_DRIVE_DEFAULT_QUOTA_BYTES`.
pub const DEFAULT_QUOTA_BYTES: u64 = 100 * 1024 * 1024 * 1024;

/// Whether users may change their own storage cap from Settings
/// (FL-57 gating rule). Default `true`; overridden by
/// `OPEN_DRIVE_QUOTA_USER_EDITABLE=false`. When `false` the cap still
/// applies and is shown, but the Settings control is disabled and the
/// typed settings endpoint rejects quota changes server-side. An admin
/// enforces a fixed quota by setting `users.quota_bytes` directly in
/// the DB AND setting this flag false.
pub const QUOTA_USER_EDITABLE_DEFAULT: bool = true;

// ---------------------------------------------------------------------------
// Runtime configuration
// ---------------------------------------------------------------------------

/// Runtime configuration, loaded once at startup from environment
/// variables prefixed with [`ENV_PREFIX`] (FR-O5). All defaults live in
/// the constants above; this struct only holds the resolved values.
#[derive(Debug, Clone)]
pub struct Config {
    /// Bind address, e.g. `127.0.0.1`.
    pub host: String,
    /// HTTP port.
    pub port: u16,
    /// Public base URL for share links / signed URLs (FR-O2).
    pub public_url: String,
    /// Tracing log filter, e.g. `info` or `open_drive=debug`.
    pub log_level: String,
    /// SQLite connection string.
    pub database_url: String,
    /// Blob-store root directory.
    pub blob_root: PathBuf,
    /// Staging directory for in-progress tus uploads.
    pub staging_dir: PathBuf,
    /// Directory the built frontend is served from.
    pub frontend_dist_dir: PathBuf,
    /// Server secret used to sign session/upload tokens. Never hardcode a
    /// value: if the env var is absent an ephemeral random secret is
    /// generated at startup (valid only for that process; sessions do not
    /// survive a restart). Set `OPEN_DRIVE_SECRET_KEY` in production.
    pub secret_key: String,
    /// Whether the secret key was generated ephemerally (startup warning).
    pub secret_key_ephemeral: bool,
    /// Default page size for cursor-paginated listings.
    pub page_size_default: u32,
    /// Upload-JWT lifetime in seconds (clamped to the FR-E4 range).
    pub upload_jwt_lifetime_secs: u64,
    /// Web session expiry in seconds.
    pub session_expiry_secs: u64,
    /// Login API-JWT lifetime in seconds.
    pub api_jwt_lifetime_secs: u64,
    /// Maximum registration attempts per client IP per window (FR-A4).
    /// Default is `REGISTER_RATE_LIMIT_MAX_ATTEMPTS` (10/hour); tunable
    /// via `OPEN_DRIVE_REGISTER_RATE_LIMIT_MAX_ATTEMPTS` — the e2e job
    /// raises it because the suite registers one user per test from a
    /// single IP and would otherwise trip the anti-farming limit.
    pub register_rate_limit_max_attempts: u32,
    /// Number of recent versions kept per file (D2).
    pub version_retention_count: u32,
    /// Days activity events stay online (D3).
    pub activity_retention_days: u64,
    /// Default JPEG quality (Balanced preset).
    pub jpeg_quality_default: u8,
    /// Default PNG optimisation level (Balanced preset).
    pub png_optimization_default: u8,
    /// Default "keep original file" toggle (D8: ON).
    pub keep_original_default: bool,
    /// Default "strip metadata on re-encode" toggle.
    pub strip_metadata_default: bool,
    /// tus upload-session expiry in seconds.
    pub tus_upload_expiry_secs: u64,
    /// SQLite busy timeout in seconds.
    pub db_busy_timeout_secs: u64,
    /// Maximum pooled SQLite connections.
    pub db_max_connections: u32,
    /// Job-worker poll interval in seconds.
    pub job_poll_interval_secs: u64,
    /// Maximum concurrent compression encodes.
    pub job_concurrency_compress: usize,
    /// Small-file (single-request) upload cap in bytes.
    pub small_upload_max_bytes: u64,
    /// Maximum total size in bytes of a single tus upload.
    pub tus_max_upload_bytes: u64,
    /// Default per-user storage quota in bytes (FL-57). A per-user
    /// `users.quota_bytes` value overrides this; NULL means this default.
    pub default_quota_bytes: u64,
    /// Whether users may change their own storage cap from Settings
    /// (FL-57 gating rule). `false` disables the Settings control and
    /// the server rejects quota changes on the settings endpoint.
    pub quota_user_editable: bool,
    /// Maximum avatar upload size in bytes (review-fix item 10;
    /// `AVATAR_MAX_BYTES` default, `OPEN_DRIVE_AVATAR_MAX_BYTES` override).
    pub avatar_max_bytes: u64,
    /// Default share-link expiry in days.
    pub share_default_expiry_days: u64,
    /// Maximum share-link expiry in days (FR-S5 admin knob).
    pub share_max_expiry_days: u64,
    /// Whether editor share links require a password (FR-S5 admin knob).
    pub share_require_password_for_editor_links: bool,
    /// Share-session lifetime in seconds (FR-S2 unlock flow).
    pub share_session_lifetime_secs: u64,
    /// Whether `file.previewed` is logged for shared files (FR-L10).
    pub log_preview_shared: bool,
    /// Whether `file.previewed` is logged for a user's own files (FR-L10).
    pub log_preview_own: bool,
    /// Directory archived activity-log exports are written to (FR-L7).
    pub activity_archive_dir: PathBuf,
}

impl Config {
    /// Load configuration from the process environment (`OPEN_DRIVE_*`).
    pub fn from_env() -> Result<Self, AppError> {
        let vars: HashMap<String, String> = std::env::vars()
            .filter(|(key, _)| key.starts_with(ENV_PREFIX))
            .collect();
        Self::from_map(&vars)
    }

    /// Load configuration from an explicit map of env-style variables.
    /// This is the testable core of [`Config::from_env`]; tests use it so
    /// they never mutate the process environment.
    pub fn from_map(vars: &HashMap<String, String>) -> Result<Self, AppError> {
        let get = |name: &str| vars.get(&format!("{ENV_PREFIX}{name}")).cloned();

        let upload_jwt_lifetime_secs = parse_u64(
            get("UPLOAD_JWT_LIFETIME_SECS"),
            UPLOAD_JWT_LIFETIME_SECS_DEFAULT,
        )?
        .clamp(UPLOAD_JWT_LIFETIME_SECS_MIN, UPLOAD_JWT_LIFETIME_SECS_MAX);

        let (secret_key, secret_key_ephemeral) = match get("SECRET_KEY") {
            Some(value) if !value.trim().is_empty() => (value, false),
            _ => (crate::auth::generate_token_hex(SECRET_KEY_BYTES), true),
        };

        Ok(Self {
            host: get("HOST").unwrap_or_else(|| DEFAULT_HOST.to_string()),
            port: parse_u16(get("PORT"), DEFAULT_PORT)?,
            public_url: get("PUBLIC_URL").unwrap_or_else(|| DEFAULT_PUBLIC_URL.to_string()),
            log_level: get("LOG_LEVEL").unwrap_or_else(|| DEFAULT_LOG_LEVEL.to_string()),
            database_url: get("DATABASE_URL").unwrap_or_else(|| DEFAULT_DATABASE_URL.to_string()),
            blob_root: PathBuf::from(
                get("BLOB_ROOT").unwrap_or_else(|| DEFAULT_BLOB_ROOT.to_string()),
            ),
            staging_dir: PathBuf::from(
                get("STAGING_DIR").unwrap_or_else(|| DEFAULT_STAGING_DIR.to_string()),
            ),
            frontend_dist_dir: PathBuf::from(
                get("FRONTEND_DIST_DIR").unwrap_or_else(|| DEFAULT_FRONTEND_DIST_DIR.to_string()),
            ),
            secret_key,
            secret_key_ephemeral,
            page_size_default: parse_u32(get("PAGE_SIZE_DEFAULT"), PAGE_SIZE_DEFAULT)?
                .clamp(1, PAGE_SIZE_MAX),
            upload_jwt_lifetime_secs,
            session_expiry_secs: parse_u64(
                get("SESSION_EXPIRY_SECS"),
                SESSION_EXPIRY_SECS_DEFAULT,
            )?,
            api_jwt_lifetime_secs: parse_u64(
                get("API_JWT_LIFETIME_SECS"),
                API_JWT_LIFETIME_SECS_DEFAULT,
            )?,
            register_rate_limit_max_attempts: parse_u32(
                get("REGISTER_RATE_LIMIT_MAX_ATTEMPTS"),
                REGISTER_RATE_LIMIT_MAX_ATTEMPTS,
            )?,
            version_retention_count: parse_u32(
                get("VERSION_RETENTION_COUNT"),
                VERSION_RETENTION_COUNT,
            )?,
            activity_retention_days: parse_u64(
                get("ACTIVITY_RETENTION_DAYS"),
                ACTIVITY_RETENTION_DAYS,
            )?,
            jpeg_quality_default: parse_u8(get("JPEG_QUALITY_DEFAULT"), JPEG_QUALITY_DEFAULT)?
                .clamp(JPEG_QUALITY_MIN, JPEG_QUALITY_MAX),
            png_optimization_default: parse_u8(
                get("PNG_OPTIMIZATION_DEFAULT"),
                PNG_OPTIMIZATION_DEFAULT,
            )?
            .clamp(PNG_OPTIMIZATION_MIN, PNG_OPTIMIZATION_MAX),
            keep_original_default: parse_bool(get("KEEP_ORIGINAL_DEFAULT"), KEEP_ORIGINAL_DEFAULT)?,
            strip_metadata_default: parse_bool(
                get("STRIP_METADATA_DEFAULT"),
                STRIP_METADATA_DEFAULT,
            )?,
            tus_upload_expiry_secs: parse_u64(
                get("TUS_UPLOAD_EXPIRY_SECS"),
                TUS_UPLOAD_EXPIRY_SECS,
            )?,
            db_busy_timeout_secs: parse_u64(get("DB_BUSY_TIMEOUT_SECS"), DB_BUSY_TIMEOUT_SECS)?,
            db_max_connections: parse_u32(get("DB_MAX_CONNECTIONS"), DB_MAX_CONNECTIONS)?,
            job_poll_interval_secs: parse_u64(
                get("JOB_POLL_INTERVAL_SECS"),
                JOB_POLL_INTERVAL_SECS,
            )?,
            job_concurrency_compress: parse_usize(
                get("JOB_CONCURRENCY_COMPRESS"),
                JOB_CONCURRENCY_COMPRESS,
            )?,
            small_upload_max_bytes: parse_u64(
                get("SMALL_UPLOAD_MAX_BYTES"),
                SMALL_UPLOAD_MAX_BYTES,
            )?,
            tus_max_upload_bytes: parse_u64(get("TUS_MAX_UPLOAD_BYTES"), TUS_MAX_UPLOAD_BYTES)?,
            default_quota_bytes: parse_u64(get("DEFAULT_QUOTA_BYTES"), DEFAULT_QUOTA_BYTES)?,
            quota_user_editable: parse_bool(
                get("QUOTA_USER_EDITABLE"),
                QUOTA_USER_EDITABLE_DEFAULT,
            )?,
            avatar_max_bytes: parse_u64(get("AVATAR_MAX_BYTES"), AVATAR_MAX_BYTES)?,
            share_default_expiry_days: parse_u64(
                get("SHARE_DEFAULT_EXPIRY_DAYS"),
                SHARE_DEFAULT_EXPIRY_DAYS,
            )?,
            share_max_expiry_days: parse_u64(get("SHARE_MAX_EXPIRY_DAYS"), SHARE_MAX_EXPIRY_DAYS)?,
            share_require_password_for_editor_links: parse_bool(
                get("SHARE_REQUIRE_PASSWORD_FOR_EDITOR_LINKS"),
                SHARE_REQUIRE_PASSWORD_FOR_EDITOR_LINKS_DEFAULT,
            )?,
            share_session_lifetime_secs: parse_u64(
                get("SHARE_SESSION_LIFETIME_SECS"),
                SHARE_SESSION_LIFETIME_SECS,
            )?,
            log_preview_shared: parse_bool(get("LOG_PREVIEW_SHARED"), LOG_PREVIEW_SHARED_DEFAULT)?,
            log_preview_own: parse_bool(get("LOG_PREVIEW_OWN"), LOG_PREVIEW_OWN_DEFAULT)?,
            activity_archive_dir: PathBuf::from(
                get("ACTIVITY_ARCHIVE_DIR")
                    .unwrap_or_else(|| DEFAULT_ACTIVITY_ARCHIVE_DIR.to_string()),
            ),
        })
    }

    /// SQLite busy timeout as a [`Duration`].
    pub fn db_busy_timeout(&self) -> Duration {
        Duration::from_secs(self.db_busy_timeout_secs)
    }

    /// Job-worker poll interval as a [`Duration`].
    pub fn job_poll_interval(&self) -> Duration {
        Duration::from_secs(self.job_poll_interval_secs)
    }

    /// Upload-JWT lifetime as a [`Duration`].
    pub fn upload_jwt_lifetime(&self) -> Duration {
        Duration::from_secs(self.upload_jwt_lifetime_secs)
    }

    /// Share-session lifetime as a [`Duration`].
    pub fn share_session_lifetime(&self) -> Duration {
        Duration::from_secs(self.share_session_lifetime_secs)
    }

    /// Session expiry as a [`Duration`].
    pub fn session_expiry(&self) -> Duration {
        Duration::from_secs(self.session_expiry_secs)
    }

    /// Login API-JWT lifetime as a [`Duration`].
    pub fn api_jwt_lifetime(&self) -> Duration {
        Duration::from_secs(self.api_jwt_lifetime_secs)
    }

    /// tus upload-session expiry as a [`Duration`].
    pub fn tus_upload_expiry(&self) -> Duration {
        Duration::from_secs(self.tus_upload_expiry_secs)
    }
}

/// Length in bytes of the generated ephemeral secret key.
/// Implementation choice: 32 bytes (256 bits), the standard size for an
/// HMAC signing key.
pub const SECRET_KEY_BYTES: usize = 32;

fn invalid_value() -> AppError {
    // The message is a stable key, never the offending value (NFR-S6:
    // no secrets in error messages).
    AppError::validation_failed("config.invalid_value")
}

fn parse_u64(raw: Option<String>, default: u64) -> Result<u64, AppError> {
    match raw {
        Some(value) => value.trim().parse().map_err(|_| invalid_value()),
        None => Ok(default),
    }
}

fn parse_u32(raw: Option<String>, default: u32) -> Result<u32, AppError> {
    match raw {
        Some(value) => value.trim().parse().map_err(|_| invalid_value()),
        None => Ok(default),
    }
}

fn parse_u16(raw: Option<String>, default: u16) -> Result<u16, AppError> {
    match raw {
        Some(value) => value.trim().parse().map_err(|_| invalid_value()),
        None => Ok(default),
    }
}

fn parse_u8(raw: Option<String>, default: u8) -> Result<u8, AppError> {
    match raw {
        Some(value) => value.trim().parse().map_err(|_| invalid_value()),
        None => Ok(default),
    }
}

fn parse_usize(raw: Option<String>, default: usize) -> Result<usize, AppError> {
    match raw {
        Some(value) => value.trim().parse().map_err(|_| invalid_value()),
        None => Ok(default),
    }
}

fn parse_bool(raw: Option<String>, default: bool) -> Result<bool, AppError> {
    match raw {
        Some(value) => value.trim().parse().map_err(|_| invalid_value()),
        None => Ok(default),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty_map() -> HashMap<String, String> {
        HashMap::new()
    }

    #[test]
    fn settings_defaults_are_supported_values() {
        // The migration 0022 column defaults ('en' / 'light') must agree
        // with these named constants; a drift here means new users get a
        // locale/theme the typed settings endpoints would reject.
        assert!(SUPPORTED_LOCALES.contains(&LOCALE_DEFAULT));
        assert!(SUPPORTED_THEMES.contains(&THEME_DEFAULT));
        assert_eq!(SUPPORTED_LOCALES.len(), 9);
        assert_eq!(SUPPORTED_THEMES.len(), 3);
    }

    #[test]
    fn quota_defaults_to_100_gb_and_is_user_editable() {
        // FL-57: default cap 100 GB, confirmed by Abdullah 2026-12-10.
        // 100 GB is 100 x 1024^3 bytes (binary convention, as for the
        // ZIP cap); the UI formats it as "100 GB".
        let config = Config::from_map(&empty_map()).expect("defaults must load");
        assert_eq!(config.default_quota_bytes, DEFAULT_QUOTA_BYTES);
        assert_eq!(config.default_quota_bytes, 100 * 1024 * 1024 * 1024);
        assert!(config.quota_user_editable);
        assert_eq!(config.avatar_max_bytes, AVATAR_MAX_BYTES);
    }

    #[test]
    fn quota_default_and_editable_flag_are_env_overridable() {
        let mut vars = empty_map();
        vars.insert(
            "OPEN_DRIVE_DEFAULT_QUOTA_BYTES".to_string(),
            "1073741824".to_string(),
        );
        vars.insert(
            "OPEN_DRIVE_QUOTA_USER_EDITABLE".to_string(),
            "false".to_string(),
        );
        let config = Config::from_map(&vars).expect("overrides must load");
        assert_eq!(config.default_quota_bytes, 1_073_741_824);
        assert!(!config.quota_user_editable);
    }

    #[test]
    fn defaults_match_the_named_constants() {
        let config = Config::from_map(&empty_map()).expect("defaults must load");
        assert_eq!(config.host, DEFAULT_HOST);
        assert_eq!(config.port, DEFAULT_PORT);
        assert_eq!(config.public_url, DEFAULT_PUBLIC_URL);
        assert_eq!(config.database_url, DEFAULT_DATABASE_URL);
        assert_eq!(config.page_size_default, PAGE_SIZE_DEFAULT);
        assert_eq!(
            config.upload_jwt_lifetime_secs,
            UPLOAD_JWT_LIFETIME_SECS_DEFAULT
        );
        assert_eq!(config.version_retention_count, VERSION_RETENTION_COUNT);
        assert_eq!(config.activity_retention_days, ACTIVITY_RETENTION_DAYS);
        assert_eq!(config.jpeg_quality_default, JPEG_QUALITY_DEFAULT);
        assert_eq!(config.png_optimization_default, PNG_OPTIMIZATION_DEFAULT);
        assert!(config.keep_original_default);
        assert!(config.strip_metadata_default);
        assert!(config.secret_key_ephemeral);
        assert_eq!(config.secret_key.len(), SECRET_KEY_BYTES * 2);
        assert_eq!(config.share_max_expiry_days, SHARE_MAX_EXPIRY_DAYS);
        assert!(!config.share_require_password_for_editor_links);
        assert_eq!(
            config.share_session_lifetime_secs,
            SHARE_SESSION_LIFETIME_SECS
        );
        assert!(config.log_preview_shared);
        assert!(!config.log_preview_own);
        assert_eq!(
            config.activity_archive_dir,
            PathBuf::from(DEFAULT_ACTIVITY_ARCHIVE_DIR)
        );
    }

    #[test]
    fn env_overrides_are_applied() {
        let mut vars = HashMap::new();
        vars.insert(
            format!("{ENV_PREFIX}PORT"),
            PORT_OVERRIDE_TEST_VALUE.to_string(),
        );
        vars.insert(
            format!("{ENV_PREFIX}JPEG_QUALITY_DEFAULT"),
            JPEG_QUALITY_OVERRIDE_TEST_VALUE.to_string(),
        );
        vars.insert(
            format!("{ENV_PREFIX}SECRET_KEY"),
            SECRET_KEY_OVERRIDE_TEST_VALUE.to_string(),
        );
        let config = Config::from_map(&vars).expect("overrides must load");
        assert_eq!(config.port, PORT_OVERRIDE_TEST_VALUE);
        assert_eq!(
            config.jpeg_quality_default,
            JPEG_QUALITY_OVERRIDE_TEST_VALUE
        );
        assert_eq!(config.secret_key, SECRET_KEY_OVERRIDE_TEST_VALUE);
        assert!(!config.secret_key_ephemeral);
    }

    #[test]
    fn out_of_range_values_are_clamped_to_the_documented_range() {
        let mut vars = HashMap::new();
        vars.insert(
            format!("{ENV_PREFIX}UPLOAD_JWT_LIFETIME_SECS"),
            UPLOAD_JWT_LIFETIME_ABOVE_MAX.to_string(),
        );
        vars.insert(
            format!("{ENV_PREFIX}JPEG_QUALITY_DEFAULT"),
            JPEG_QUALITY_ABOVE_MAX.to_string(),
        );
        vars.insert(
            format!("{ENV_PREFIX}PAGE_SIZE_DEFAULT"),
            PAGE_SIZE_ABOVE_MAX.to_string(),
        );
        let config = Config::from_map(&vars).expect("clamping must load");
        assert_eq!(
            config.upload_jwt_lifetime_secs,
            UPLOAD_JWT_LIFETIME_SECS_MAX
        );
        assert_eq!(config.jpeg_quality_default, JPEG_QUALITY_MAX);
        assert_eq!(config.page_size_default, PAGE_SIZE_MAX);
    }

    #[test]
    fn invalid_values_are_rejected_with_a_stable_key() {
        let mut vars = HashMap::new();
        vars.insert(format!("{ENV_PREFIX}PORT"), "not-a-port".to_string());
        let err = Config::from_map(&vars).expect_err("invalid port must fail");
        assert_eq!(err.code(), "validation_failed");
    }

    /// Test-only port value (not a business default).
    const PORT_OVERRIDE_TEST_VALUE: u16 = 8080;
    /// Test-only JPEG quality override (inside the 60–95 slider range).
    const JPEG_QUALITY_OVERRIDE_TEST_VALUE: u8 = 90;
    /// Test-only secret override; never a real secret.
    const SECRET_KEY_OVERRIDE_TEST_VALUE: &str = "test-only-secret-key";
    /// Test-only JWT lifetime above the FR-E4 ceiling (15 minutes).
    const UPLOAD_JWT_LIFETIME_ABOVE_MAX: u64 = 3600;
    /// Test-only JPEG quality above the slider maximum.
    const JPEG_QUALITY_ABOVE_MAX: u8 = 99;
    /// Test-only page size above the listing maximum.
    const PAGE_SIZE_ABOVE_MAX: u32 = 5000;
}
