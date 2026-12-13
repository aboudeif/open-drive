# Changelog

All notable changes to Open Drive are documented here. The format is
based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

### Added

- SDK publishing preparation + SDK CI coverage (2026-12-12, Abdullah
  approved both): the Node/Python/PHP SDKs are renamed to their
  registry names (`open-drive` on npm, `open-drive` on PyPI,
  `aboudeif/open-drive` on Packagist — availability verified, nothing
  published yet) and versioned independently of the server, starting
  at 0.1.0. Package metadata completed for all three registries
  (npm `files` whitelist + `publishConfig`, PyPI classifiers/URLs/
  LICENSE/MANIFEST.in, Composer support URLs); `PUBLISHING.md` is the
  per-registry release runbook, including the finding that Packagist
  cannot publish `sdks/php` from this monorepo and needs a
  subtree-split mirror repo. CI gains `sdk-node`, `sdk-php` (with
  `composer validate --strict`) and `sdk-python` jobs running the SDK
  suites on every push. No app version bump (stays 0.2.0).

### Changed

- Python SDK distribution renamed from `open-drive` to
  `open-drive-sdk` before its first PyPI publication (2026-12-13,
  Abdullah approved): PyPI already has an unrelated `opendrive`
  project and separator-insensitive similarity checks would make the
  shorter name collide. The import package remains `open_drive`, the
  SDK version remains 0.1.0, and nothing has been published yet.

## [0.2.0] - 2026-12-09

### Added

- Phase 2 Batch C (2026-12-10): job improvements. Failed jobs retry
  with exponential backoff (30 s, then 60 s, capped at 30 min) instead
  of immediately, and a job that exhausts its 3 attempts moves to the
  dead-letter state `dead` (never claimed again) with the stable
  failure message key stored as `last_error`. New owner-scoped
  endpoints `GET /api/v1/jobs/{id}` and `GET /api/v1/jobs`
  (`?status=` filter, cursor-paginated); another user's job — or an
  owner-less system job — answers `NotFound`. No version bump (stays
  0.2.0).

- Phase 2 Batch A (2026-12-10): media extraction core. Video
  metadata (duration, dimensions, codec) from a hand-rolled pure-Rust
  ISOBMFF + Matroska/WebM parser — no ffprobe, no new dependency
  (decision D-07). Embedded audio cover art is served as thumbnails
  through the existing thumbnail endpoint. EXIF orientation (1–8) and
  camera (`Make Model`) are now persisted, GPS coordinates are stored
  per FR-D6 (owner/admin DTOs only, never in share previews), and
  audio tags/duration are re-extracted from the full file at finalize
  so end-of-file tags (e.g. ID3v1) are no longer missed. New `FileDto`
  fields: `orientation`, `camera`, `codec`, `has_artwork`,
  `gps_latitude`, `gps_longitude`. No version bump (stays 0.2.0).

- UI feedback round: grid files view with folder icons and thumbnails,
  hover-reveal file controls, floating collapsible uploads list with real
  progress, Videos view, search as a tool on every files page and home,
  7 new locales, settings gear menu, activity format (day, time, file
  name once, activity, username), iPhone-standard polish, new logo and
  app icon.

### Fixed

- Phase 2 Batch C (2026-12-10): the hourly `prune_thumbnails` job
  could never be enqueued — migration 0012 constrained the `jobs.kind`
  CHECK to six values and `prune_thumbnails` was not among them, so
  every hourly enqueue failed with a CHECK violation (logged by the
  maintenance loop) and the orphan-thumbnail sweep never ran as a job.
  Migration 0025 widens the CHECK to all seven kinds; a regression
  test enqueues and claims a `prune_thumbnails` job.

- Phase 5 §6 audit fixes V1–V3: cursor overfetch now uses the single
  `PAGE_OVERFETCH_ROWS` constant everywhere (no bare `+ 1`, no local
  duplicate); upload progress uses the named `PERCENT_SCALE` constant;
  fallback content type defined once and shared between the files and
  shares routes.

### Changed

- Phase 1 Batch 5 (2026-12-10): the frontend, JS SDK and e2e suite now
  call `/api/v1` only — no client code calls `/v1` anymore (the `/v1`
  backend routes are untouched; their deletion is the next batch).
  Responses are unwrapped from the `{data, meta}` envelope, errors
  are read as `{error: {code, message, details, request_id}}` and the
  request id is shown with errors. Renamed resources adopted (`/nodes`,
  `POST /folders`, `/me`, `/trash`, `/files/{id}/download`,
  `POST /nodes/{id}/move`, `GET /nodes/{id}/path`,
  `GET /api/v1/activity/{id}`, `GET /api/v1/shares`), server sort on
  the file list, and typed settings (`GET/PATCH /api/v1/settings`,
  `GET/PUT /api/v1/settings/compression`, used-only storage usage).
  On login and app startup the server locale/theme (from `/me`)
  overwrite the localStorage fallback; the legacy profile returned by
  the auth endpoints is never read for settings. One minimal backend
  fix: the envelope now also unwraps comment pages (`threads`).

- Phase 1 Batch 6 (2026-12-10): the legacy `/v1` mount is deleted
  (atomic cutover, no alias). The live API is `/api/v1` only; any
  former `/v1…` path answers 404 with the standard error body,
  never the SPA fallback. The legacy profile endpoints
  (`/users/me`, `/users/me/quota`) and the dispatching
  `POST /v1/files` (multipart-or-folder) are gone with it; folder
  creation is `POST /api/v1/folders` and the profile is the typed
  `GET/PATCH /api/v1/me`. Tus creation `Location` is always
  `/api/v1/uploads/{id}`. The `/v1` backend test suites are deleted;
  the `/api/v1` suites cover the cutover including a negative test
  asserting 404 for former `/v1` paths.

## [0.1.0] - Unreleased

### Added

- Foundation (Stream 1): Cargo workspace (`open-drive-core` library,
  `open-drive` server binary, Leptos CSR frontend skeleton), Rust
  1.100.1 toolchain pin, edition 2024.
- Single authoritative config/defaults module (`crates/core/src/config.rs`,
  NFR-C4) with every limit, timeout and size as a named, documented
  constant; environment variables prefixed `OPEN_DRIVE_`.
- Machine-readable `AppError` codes mapped to HTTP statuses, returned as
  `{"code": ..., "message": ...}`.
- SQLite (WAL mode, `busy_timeout`, `foreign_keys = ON`) with embedded
  sqlx migrations for all MVP tables (users, folders, blobs, files,
  versions, comments, activity events, FTS5, shares, API keys, uploads,
  jobs); append-only trigger on `activity_events`.
- Content-addressed local-filesystem blob store behind a narrow
  `BlobStore` trait (streaming put/get, atomic promotion).
- BLAKE3 hashing helpers + SHA-256 interoperability column helper.
- argon2id password hashing/verification (OWASP parameters).
- Durable in-process job queue (`jobs` table, claim/complete/fail,
  `spawn_blocking` for CPU-heavy work).
- Single audit writer `audit::record` (same-transaction writes, event
  catalogue as a data file).
- axum 0.8 server with `/healthz`, `/v1` scope placeholder, `ServeDir`
  static frontend serving with `index.html` fallback, graceful shutdown.
- Leptos 0.8.23 CSR frontend skeleton with English + Arabic locale files.
- CI (GitHub Actions): fmt, clippy (`-D warnings`), tests, release
  build, cargo-audit (report-only) + cargo-deny (licences/bans),
  frontend trunk build, Playwright e2e smoke test, Cargo.lock
  generation job.
- Docker multi-stage build, `docker-compose.yml`, `litestream.yml`,
  `Caddyfile.example`.
