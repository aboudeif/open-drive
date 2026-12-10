# COMPLIANCE.md — Stream 1 foundation notes

Project: Open Drive (OSP-2026-005), MVP 0.1.0. This file records every
implementation choice Stream 1 made where docs 02/03 gave no number,
every deviation from doc 03, and the verified crate versions. It is the
input for the Phase 5 §6 compliance audit (doc 02 §3, NFR-C1–C5) — the
audit re-checks this file against the code.

## 1. Verified versions (checked against crates.io on 2026-12-08)

| Crate / tool | Pinned version | Source doc value | Change? |
|---|---|---|---|
| Rust stable | **1.100.1** (2026-11-27) | doc 03 §2.1: "whatever crates require" | Set explicitly; MSRV floor 1.94.0 (sqlx 0.9.1) |
| axum | **=0.8.9** | doc 00/03: 0.8.9 | None — confirmed still latest |
| tower-http | **=0.7.1** | doc 00: 0.7 (via axum skill) | Pinned 0.7.1 (2026-08-31) |
| sqlx | **=0.9.1** | doc 00 §(b): 0.9.0 in a comparison | **Changed 0.9.0 → 0.9.1** (2026-11-18, MSRV 1.94.0) |
| tokio | 1.x (1.54.x observed) | — | Caret range; lockfile pins exact |
| Leptos | **=0.8.23** | doc 03 D4: Leptos recommended, no version | Pinned latest stable 0.8.23 (2026-10-31); 0.9.0 is still RC (rc2, 2026-12-04) so the stable 0.8 line was chosen deliberately |
| trunk | **0.22.2** | — | Pinned latest (2026-11-18) in CI + Dockerfile |
| blake3 | 1.x | doc 00: 1.0.0 | Caret range |
| argon2 | 0.5 | doc 03 §2.10 | Caret range |
| serde / serde_json | 1.x | — | Caret range |
| thiserror | 2.x | — | Caret range |
| tracing / tracing-subscriber | 0.1 / 0.3 | — | Caret range |
| rand | 0.9 | — | Caret range |
| uuid | 1.x (v4) | — | Caret range |
| base64 | 0.22 | — | Caret range |
| sha2 | 0.10 | — | Caret range |
| async-trait | 0.1 | — | Caret range |
| bytes / futures / tokio-util | 1 / 0.3 / 0.7 | — | Caret range |
| console_error_panic_hook | 0.1 | — | Frontend only |
| Node (e2e job) | 22 | doc 03 CI pattern | As specified in the task |
| Playwright (e2e job) | `@playwright/test@latest` via npx | — | Deliberately unpinned: e2e tooling only, not shipped code; pin it when Stream 7 lands real UI tests |

No pinned version from docs 00/03 was yanked or missing. The only
changes are sqlx 0.9.0 → 0.9.1 and the new pins (Rust 1.100.1, Leptos
0.8.23, trunk 0.22.2, tower-http 0.7.1), all verified on crates.io
2026-12-08.

## 2. Cargo.lock — committed, generated locally

Local Cargo exists in this VM (`~/.cargo/bin/cargo`, Rust 1.100.1,
verified 2026-12-10): `cargo check` / `cargo test` run locally as a
pre-CI gate. `Cargo.lock` is committed and pinned; the CI `lockfile`
job (`.github/workflows/ci.yml`) only regenerates it when it is
absent or out of date. **Do not hand-write a lockfile.**

## 3. Implementation choices where docs 02/03 gave no number

All of these live as named, documented constants in
`crates/core/src/config.rs` (NFR-C4). "Doc value" means the number came
from doc 02/03; "choice" means Stream 1 chose it and documented why.

| Constant | Value | Source / reasoning |
|---|---|---|
| `PAGE_SIZE_DEFAULT` / `PAGE_SIZE_MAX` | 100 / 1000 | Doc 02 FR-F8 |
| `COMMENT_MAX_CHARS` | 2000 | Doc 02 D5 (approved) |
| `VERSION_RETENTION_COUNT` | 10 | Doc 02 D2 (approved) |
| `VERSION_RETENTION_DAYS` | 30 | Doc 00 §(b) literature value; recorded as the alternate bound for a future "whichever first" rule; MVP enforces count only |
| `TRASH_RETENTION_DAYS` | 30 | Choice: same window as version retention (FR-F6 gives no number) |
| `ACTIVITY_RETENTION_DAYS` | 180 | Doc 02 D3 (approved) |
| `JPEG_QUALITY_DEFAULT` / `MIN` / `MAX` | 85 / 60 / 95 | Doc 02 FR-C2/FR-C6 |
| `JPEG_QUALITY_MAXIMUM_MIN` / `MAX` | 75 / 80 | Doc 02 FR-C4 |
| `PNG_OPTIMIZATION_DEFAULT` / `MIN` / `MAX` | 2 / 0 / 6 | Doc 02 FR-C2/FR-C6 |
| `PNG_OPTIMIZATION_MAXIMUM` | 4 | Doc 02 FR-C4 |
| `ZSTD_LEVEL` | 3 | Doc 02 FR-C7 |
| `COMPRESSION_MIN_SAVING_PERCENT` | 2% | Doc 02 FR-C9 ("<2% → keep original") |
| `KEEP_ORIGINAL_DEFAULT` | true (ON) | Doc 02 D8 (approved) |
| `STRIP_METADATA_DEFAULT` | true (ON) | Doc 02 FR-C11 |
| `THUMBNAIL_GRID_PX` / `THUMBNAIL_LIGHTBOX_PX` | 256 / 1280 | Doc 02 FR-D4 |
| `AUDIO_ARTWORK_MAX_BYTES` | 8 MiB | Choice (Phase 2 item 2.4): far above any sane cover image, far below the 256 MiB job input cap — artwork above it is skipped, never fatal |
| `MAX_IMAGE_PIXELS` | 100,000,000 (100 MP) | Choice: above any camera in MVP use, below memory-exhaustion range |
| `MAX_DECODED_BYTES` | 512 MiB | Choice: matches a 100 MP RGBA decode budget |
| `TEXT_EXTRACT_INPUT_MAX_BYTES` | 10 MiB | Choice: larger files stay name-searchable only (FR-Q2) |
| `TEXT_EXTRACT_CHARS_MAX` | 1,000,000 | Choice: caps FTS index growth per file |
| `SMALL_UPLOAD_MAX_BYTES` | 100 MiB | Choice: larger files must use tus (FR-F2) |
| `JSON_BODY_LIMIT_BYTES` | 1 MiB | Choice: file bytes never travel as JSON |
| `DEFAULT_BODY_LIMIT_BYTES` | 2 MiB | Choice: axum's own default, made explicit |
| `IO_CHUNK_SIZE_BYTES` | 64 KiB | Choice: page/pipe size; matches tower-http ServeDir read buffer |
| `TUS_UPLOAD_EXPIRY_SECS` | 24 h | Choice: abandoned-upload sweep window (FR-F2 expiration extension) |
| `UPLOAD_JWT_LIFETIME_SECS_DEFAULT` / `MIN` / `MAX` | 600 s / 300 s / 900 s | Doc 02 FR-E4 (5–15 min, default 10) |
| `SESSION_EXPIRY_SECS_DEFAULT` | 30 days | Choice: common "remember me" window |
| `AUTH_RATE_LIMIT_MAX_ATTEMPTS` / `WINDOW_SECS` | 5 / 900 s (15 min) | Choice: OWASP-style failed-login limit (FR-A4) |
| `UPLOAD_CREATE_RATE_LIMIT_MAX` / `WINDOW_SECS` | 60 / 3600 s (1 h) | Choice: generous for bulk upload, low enough to blunt abuse (NFR-S5) |
| `SHARE_TOKEN_BYTES` / `API_KEY_BYTES` / `SESSION_TOKEN_BYTES` | 32 each | Choice: 256-bit random tokens (NFR-S2) |
| `PASSWORD_MIN_CHARS` / `MAX_CHARS` | 8 / 128 | Choice: OWASP minimum + hashing-DoS guard |
| `ARGON2_MEMORY_KIB` / `ITERATIONS` / `PARALLELISM` / `OUTPUT_LEN_BYTES` | 19456 KiB / 2 / 1 / 32 | OWASP-recommended argon2id parameters (doc 02 FR-A1) |
| `JOB_MAX_ATTEMPTS` | 3 | Choice: standard retry bound |
| `JOB_RETRY_BASE_DELAY_SECS` | 30 s | Choice (Phase 2 item 2.7): long enough for a transient fault to clear, short enough that a retry still lands promptly |
| `JOB_RETRY_BACKOFF_MULTIPLIER` | 2 | Choice (Phase 2 item 2.7): each failed attempt doubles the wait (30 s, then 60 s, …), up to `JOB_RETRY_MAX_DELAY_SECS` |
| `JOB_RETRY_MAX_DELAY_SECS` | 1800 s (30 min) | Choice (Phase 2 item 2.7): a job that keeps failing is almost certainly broken, not transient; the cap bounds the delay formula for any attempt count (the dead-letter transition at `JOB_MAX_ATTEMPTS` fires long before it binds in practice) |
| `JOB_POLL_INTERVAL_SECS` | 5 s | Choice: responsive without busy-polling |
| `JOB_TIMEOUT_SECS_DEFAULT` | 600 s (10 min) | Choice: long enough for a large encode, short enough to notice a stuck job |
| `JOB_CONCURRENCY_COMPRESS` | 2 | Choice: mozjpeg is 3–7× slower than libjpeg-turbo (doc 00 §(d)); encodes are the scarcest CPU resource |
| `JOB_CONCURRENCY_DEFAULT` | 4 | Choice: default job concurrency |
| `SHARE_DEFAULT_EXPIRY_DAYS` | 30 | Choice: revocable at any time; default-expiry knob required by FR-S5 |
| `SHARE_MAX_EXPIRY_DAYS` | 365 | Choice: "never expires" is an explicit admin decision, not a default |
| `DB_BUSY_TIMEOUT_SECS` | 5 s | Choice: WAL-mode standard recipe (doc 00 §(b)) |
| `DB_MAX_CONNECTIONS` | 5 | Choice: SQLite has a single writer; small pool is deliberate (doc 03 risk R5) |
| `DEFAULT_QUOTA_BYTES` | `None` (unlimited) | Choice: no quota product decision yet; Stream 3 enforces when set |
| `DEFAULT_HOST` / `DEFAULT_PORT` | `127.0.0.1` / `3000` | Choice: loopback-only by default; expose via reverse proxy (FR-O2) |
| `SECRET_KEY_BYTES` | 32 | Choice: 256-bit HMAC signing key size |

## 4. Deviations from doc 03

1. **`object_store` trait → own narrow `BlobStore` trait** (doc 03
   §2.4). Doc 03 says to code against the `object_store` crate's
   `ObjectStore` trait. Stream 1 defines `crates/core/src/storage.rs`
   `BlobStore` with the same shape (put/get/delete/exists, streaming
   both ways) instead. Reasons: the MVP only needs the local-filesystem
   backend; `object_store` carries S3/GCS/Azure surface (multipart
   uploads, presigned URLs, conditional writes) the MVP never uses, and
   pinning it couples every later stream to its version churn. The
   local implementation is a drop-in that a future `object_store`-backed
   implementation can replace without touching callers. Local fs remains
   the default backend, as specified.
2. **FTS5 keying: contentless table keyed by `files.rowid`** (doc 03
   §4.1). Doc 03 sketches `files_fts(name, content) USING fts5,
   content=files, content_rowid=id`. That is not possible: the files
   primary key is TEXT (`id`) while FTS5 external-content rowids must be
   INTEGER. Implemented instead: `files_fts` is a contentless FTS5
   table (`content=''`), keyed by the `files` table's own rowid, kept
   in sync by insert/update/delete triggers; extracted text lives in
   `files.search_content`. Ranking stays `bm25(files_fts, 10.0, 1.0)` at
   query time (FR-Q1). See `migrations/0008_files_fts.sql`.
3. **`activity_events.file_id` has no foreign key** (doc 03 §4.1 shows
   `file_id UUID FK -> files`). Deliberate: the row must survive
   permanent file deletion (FR-F6/FR-L2); a FK would block the delete
   or cascade it away. Identity survives via the name/path snapshots
   (FR-L3). `version_id` keeps its FK with `ON DELETE SET NULL`.
4. **`files.current_version_id` added by `ALTER TABLE` in 0005**
   (doc 03 §4.1 lists it inline in `files`). The files↔versions
   circular FK forces the column to be added after `versions` exists;
   SQLite records the REFERENCES clause on ADD COLUMN, so the FK is
   enforced.
5. **No `object_store`, `tus-axum`, compression, or media crates yet.**
   Those belong to Streams 3–6 (tus, compression, media/search). The
   workspace does not pin them here so later streams verify versions
   at their own implementation time (doc 00: versions move).
6. **Secret handling.** `OPEN_DRIVE_SECRET_KEY` unset → an ephemeral
   random 32-byte secret is generated at startup (sessions/tokens do
   not survive a restart) with a startup warning. This keeps `cargo run`
   working for a first-time user (FR-O1) without a hardcoded secret
   (NFR-C3). Production must set the variable (README + compose say so).

## 5. §6 self-check (Stream 1 — not a substitute for the Phase 5 audit)

- **C1 (magic numbers):** every business number lives in `config.rs`
  as a named const with units, or as a named test-only const in test
  modules. The only bare literals in non-test code are `0`/`1` as
  loop/index bounds and `2` in `SECRET_KEY_BYTES * 2` (hex length) and
  hash/path slicing (`hash[..2]`, `hash[2..4]` — structural positions
  of the fan-out, documented in `storage.rs`). SQL schema defaults
  (e.g. `DEFAULT 0`, `DEFAULT 3` in `jobs.max_attempts`) are schema
  data mirroring `config.rs` constants, documented in the migration
  comments.
- **C2 (hardcoded strings):** server messages are error codes
  (`error.rs`) and stable keys; the only user-facing copy is the
  server-startup placeholder page (explicitly marked as a notice, not
  UI copy) and the frontend locale files (`crates/frontend/locales/`,
  English + Arabic). Log messages are developer-facing (exempt).
- **C3 (hardcoded env values/secrets):** all hosts/ports/paths/URLs
  come from `Config`/`OPEN_DRIVE_*`. The literal `sqlite://` prefix
  check in `db.rs` is a URL-scheme check, not an environment value.
  No secret appears in any file.
- **C4 (one config module):** `config.rs` is the only defaults module.
  `deny.toml`, `litestream.yml` and `Caddyfile.example` hold their own
  tools' settings, not application defaults.
- **C5 (data separate from code):** the event catalogue lives in
  `crates/core/data/event-catalogue.json` and is validated by
  `audit::record`; compression presets / MIME mappings are later
  streams' data files, not inline tables here.
- **Known open items for the Phase 5 audit:** (a) verify no numeric
  literal crept into Streams 2–7 code; (b) the SQL `jobs.max_attempts
  DEFAULT 3` must stay in sync with `JOB_MAX_ATTEMPTS` (noted in the
  migration); (c) the e2e job's `@playwright/test@latest` should be
  pinned when Stream 7 lands.

## 6. What Stream 1 deliberately left for later streams

- All routes except `/healthz` and the `/v1` scope (Streams 2–6).
- Auth routes/sessions/JWT minting (Stream 2, builds on `auth.rs`).
- Files/folders, tus, Range downloads, dedup/GC wiring (Stream 3,
  builds on `storage.rs`, `hash.rs`, `jobs.rs`).
- Compression services, thumbnails, text extraction (Streams 4/6).
- Shares, comments, search, activity endpoints (Streams 5–6).
- Real frontend UI, locale switching, SDK (Stream 7).
- `Cargo.lock` (CI lockfile job — see §2 above).
- No `LICENSE` file is written here: the repo already carries
  Apache-2.0 (registry row / repo setup); the parent agent adds it at
  publication if it is not already in the repo root.

## 7. Stream 4 crate versions (verified against crates.io / docs.rs / lib.rs on 2026-12-08)

| Crate | Pinned version | Verified | Licence | Used for |
|---|---|---|---|---|
| mozjpeg | `=0.10.13` | 2026-08-12 (lib.rs latest; doc 00/03 said 0.9.8 — superseded) | BSD-3-Clause | Lossy JPEG encode (Balanced Q85, Maximum Q75, 4:2:0 progressive) |
| oxipng | `=10.2.1` | 2026-09-02 (lib.rs, docs.rs changelog) | MIT | Lossless PNG optimisation (level 2 Balanced, 4 Maximum; never `--alpha` / `--scale16`) |
| zstd | `=0.14.5` | docs.rs 0.14.5 page exists | BSD-3-Clause | Generic compression, level 3, compressible types only |
| image | `=0.25.10` | 2026-03-10 (lib.rs, docs.rs changelog) | MIT OR Apache-2.0 | JPEG/PNG decode + thumbnail scaling. Features: `jpeg`, `png`, `gif`, `webp` (decode only). Its default WebP encoder is NEVER called for lossy WebP (FR-C13). |
| infer | `=0.16.0` | docs.rs 0.16.0 page | MIT | Magic-first type detection |
| mime_guess | `=2.0.5` | multiple sources agree 2.0.5 is latest | MIT | Extension fallback for detection |
| imagesize | `=0.15.0` | lib.rs | MIT | Header-only image dimensions |
| kamadak-exif | `=0.6.1` | lib.rs lists 0.6.1 as latest | MIT OR Apache-2.0 | EXIF date/camera/GPS-flag (flag only) |
| lofty | `=0.26.0` | 2026-12-05 (GitHub CHANGELOG; lib.rs still listed 0.25.5, stale) | MIT OR Apache-2.0 | Read-only audio tags + duration |

Notes:

- `tree_magic` is explicitly NOT used (unmaintained + GPL magic database — licensing trap for Apache-2.0). Detection is `infer` + `mime_guess` only.
- `mozjpeg-sys` (transitive) needs nasm + a C compiler in CI.
- `Cargo.lock` is committed and pinned; the CI lockfile job only
  regenerates it when absent or out of date (see §2).

## 8. Phase 2 Batch A — media extraction (items 2.2, 2.4, 2.5, 2.8, 2.9)

No new crate: the video parser is hand-rolled pure Rust
(`crates/core/src/services/video.rs`), so `deny.toml` needs no
change and no new licence enters the tree.

- **2.2 Video metadata (decision D-07: pure-Rust, no ffprobe).**
  ISOBMFF: `moov/mvhd` (v0 u32 / v1 u64 timescale+duration),
  `moov/trak/tkhd` (16.16 fixed-point dimensions; v0 offsets 76/80,
  v1 offsets 88/92), `moov/trak/mdia/minf/stbl/stsd` first
  sample-entry fourcc stored verbatim as `codec`. Matroska/WebM:
  EBML `Segment/Info` (`TimestampScale`, default 1,000,000 ns, +
  `Duration`) and `Segment/Tracks` first video `TrackEntry`
  (`CodecID`, `PixelWidth`/`PixelHeight`). Both parsers are
  bounds-checked over `&[u8]` and never panic: an over-declared box
  size clamps to the bytes present, a truncated file yields empty
  (or partial) metadata. `moov` normally sits at end-of-file, so the
  8 KiB finalize sniff usually cannot see it — the jobs' full-bytes
  classification is the real extraction path.
- **2.4 Audio artwork.** `lofty` `tag.pictures()`, front cover
  preferred, else first non-empty picture; above
  `AUDIO_ARTWORK_MAX_BYTES` (8 MiB) it is skipped with a debug log,
  never fatal. Artwork bytes are in-memory only (`FileMetadata`,
  never a DB column); the thumbnails job decodes them with the same
  decompression-bomb caps as image thumbnails and stores 256/1280
  PNGs through the existing `ThumbnailStore` — no second mechanism.
  Only `has_artwork` is persisted (migration 0024); `FileDto`
  serves `thumbnail_url` for audio when it is set.
- **2.5 Image orientation + camera.** EXIF Orientation 1–8 only
  (`Value::Short`, `get_uint(0)`); camera is `Make Model` with the
  duplication collapsed when Model already starts with Make.
  EXIF text is read from the raw `Value::Ascii` bytes, not
  `display_value()` — the latter renders ASCII quoted (`"Canon"`),
  which would have stored the quotes (found while writing the
  tests; the same fix now also serves the EXIF capture date).
- **2.8 Audio metadata from the full file.** `classify_staged_file`
  re-extracts audio metadata from the full staging file on disk
  (`Probe::open`, which seeks — no whole-file read) and merges it
  over the sniff's values. Two root causes were fixed together: the
  8 KiB sniff cannot see end-of-file tags, and `primary_tag()` is
  the file type's primary tag type (ID3v2 for MP3), so an
  ID3v1-only file read *no* tags at all — the shared
  `audio_metadata_from_tagged` helper now falls back to
  `first_tag()`.
- **2.9 GPS (FR-D6, decision D6).** Latitude/longitude stored as
  decimal degrees (migration 0024, range CHECKs in SQL and in code);
  DMS rationals convert as deg + min/60 + sec/3600 with N/S, E/W
  sign from the reference tags. `has_gps` now means "a usable
  coordinate pair is stored". Coordinates appear on owner/admin
  file DTOs only: `shares::PreviewItem` carries exactly
  id/name/detected_mime/category/size_bytes (pinned by a unit test
  asserting the serialized shape), and both preview SQL queries
  select only those columns. No backfill for existing files.
- **Migration 0024** (`migrations/0024_media_metadata.sql`): one
  migration for all five items — `orientation`, `camera`, `codec`,
  `has_artwork`, `gps_latitude`, `gps_longitude`, all nullable or
  defaulted, no rebuild, no `-- no-transaction` marker.
- **§6 self-check (Batch A):** no new user-facing strings (no new
  error keys, no UI copy); the only new literal-bearing code is the
  parser, whose numbers are named constants (`BOX_*`, `EBML_ID_*`,
  `EXIF_ORIENTATION_MIN/MAX`, `GPS_*`); no new environment values;
  no new data files. One pre-existing latent bug fixed in passing:
  EXIF camera/date read through `display_value()` stored quoted
  ASCII (see 2.5 above) — the camera column never stored a value
  before this batch, so no stored data is affected.

## 9. Phase 2 Batch B — video posters + thumbnail lifecycle (items 2.3, 2.6)

No new crate and no new migration: cover art is in-memory only
(`FileMetadata.video_cover_art`, like audio `artwork`), `has_artwork`
already exists (migration 0024), and thumbnails stay filesystem-keyed
with no table of their own.

- **2.3 Video posters (decision D-07: pure-Rust, no ffprobe).**
  `video::extract_video_cover_art`: ISOBMFF `moov/udta/meta/ilst/covr/data`
  (with a `moov/meta` fallback; the `data` type indicator is not
  trusted — the payload's magic decides) and Matroska
  `Segment/Attachments` (`AttachedFile`/`FileData`, an `image/*`
  MIME wins, magic decides otherwise). Payloads are capped at the
  shared embedded-artwork cap (`AUDIO_ARTWORK_MAX_BYTES`, 8 MiB —
  its doc now covers video cover art too) and magic-checked
  (`infer`, `image/*` only). The thumbnails job decodes the cover
  with the same decompression-bomb caps as image thumbnails and
  stores 256/1280 PNGs through the existing `ThumbnailStore` — no
  second mechanism. `FileDto.thumbnail_url` is now also served for
  video with `has_artwork` (audio precedent, item 2.4).
- **2.3 limitation — no frame decoding.** Extracting a poster from
  an actual video frame means locating a keyframe sample and
  decoding H.264/VP9/AV1/HEVC bitstream data into pixels: a codec,
  not a container walk. No pure-Rust decoder for those codecs is in
  the dependency tree, and adding a native decoder (or an ffprobe
  sidecar) would break D-07. Videos without embedded cover art
  therefore get no poster (the endpoint 404s, as for any file with
  no thumbnail); no frame is ever fabricated. A future approach
  needs a decoder crate or a revisited D-07 — a new decision, not a
  gap in this item.
- **2.6 Thumbnail staleness.** `handle_thumbnails` is authoritative
  for its own version only: a job whose `version_id` is not the
  file's `current_version_id` is a no-op (a retried v1 job can no
  longer overwrite v2's poster), and the job deletes the file's
  existing thumbnails before regenerating — a new version never
  keeps serving the old poster's bytes, and a poster-less new
  version (or a category change) drops thumbnails that no longer
  apply. The job is enqueued by `finalize_upload`, so the
  invalidate/regenerate runs on every new version.
- **2.6 Orphans on permanent delete.** `permanently_delete_file` /
  `permanently_delete_folder` now take the `ThumbnailStore` and
  remove the file's thumbnails after the row commit (both route
  entry points pass the app's store); a failed cleanup is logged,
  never fatal, and the sweep covers it. New job kind
  `prune_thumbnails` (hourly, via the maintenance loop) removes
  thumbnail directories whose id has no `files` row — bounded to
  `THUMBNAIL_PRUNE_MAX_ENTRIES_PER_RUN` (10,000) directories per
  run, idempotent.
- **§6 self-check (Batch B):** no new user-facing strings (no new
  error keys, no UI copy — the only new literals are log lines and
  the parser's named constants `BOX_UDTA/META/ILST/COVR/DATA`,
  `EBML_ID_ATTACHMENTS/ATTACHED_FILE/FILE_MIME_TYPE/FILE_DATA`,
  `META_HEADER_LEN`, `DATA_PAYLOAD_OFFSET`,
  `THUMBNAIL_PRUNE_MAX_ENTRIES_PER_RUN`); no new environment
  values; no new data files; no new dependencies (`Cargo.lock`
  untouched). One pre-existing behavior fixed in passing: the
  thumbnails job used to return early when both sizes existed,
  which was the staleness bug itself (see 2.6 above).
