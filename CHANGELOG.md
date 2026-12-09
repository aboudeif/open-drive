# Changelog

All notable changes to Open Drive are documented here. The format is
based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [0.2.0] - 2026-12-09

### Added

- UI feedback round: grid files view with folder icons and thumbnails,
  hover-reveal file controls, floating collapsible uploads list with real
  progress, Videos view, search as a tool on every files page and home,
  7 new locales, settings gear menu, activity format (day, time, file
  name once, activity, username), iPhone-standard polish, new logo and
  app icon.

### Fixed

- Phase 5 §6 audit fixes V1–V3: cursor overfetch now uses the single
  `PAGE_OVERFETCH_ROWS` constant everywhere (no bare `+ 1`, no local
  duplicate); upload progress uses the named `PERCENT_SCALE` constant;
  fallback content type defined once and shared between the files and
  shares routes.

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
