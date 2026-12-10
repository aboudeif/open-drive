# Open Drive

**Open-source Google Drive alternative in Rust — self-hosted, single binary.**

Open Drive is a file drive programmers can embed in their own websites:
upload, browse, organise and share files and folders, with compression
of files and images during upload, comments, per-file activity history —
plus a free desktop app to end file/photo chaos on desktop.

> **Status: under development — v0.2.0 in progress.** The foundation
> (server skeleton, core library, migrations, CI) is in place. Auth,
> files, sharing, comments, search and the web UI land stream by stream.

- **License:** Apache-2.0 (see `LICENSE`; the project is open-source).
- **Stack:** Rust (axum 0.8 + SQLite WAL + sqlx), Leptos (Rust/WASM) web UI.
- **Deployment:** one binary, no mandatory database server, no paid service.

## Quickstart

```sh
cargo run --release
# Server listens on http://127.0.0.1:3000
# /healthz -> {"status":"ok"}
```

Then open <http://127.0.0.1:3000>. The first run creates `data/` (SQLite
database, blob store, upload staging) automatically.

### Build the web UI

```sh
cargo install trunk --version 0.22.2 --locked
rustup target add wasm32-unknown-unknown
cd crates/frontend && trunk build
```

The server serves `crates/frontend/dist/` when it exists; until then it
serves a placeholder page and still answers the API.

### Docker

```sh
docker compose up --build
```

See `docker-compose.yml`. The database and blobs live in a named volume;
back them up with Litestream (see `litestream.yml`).

## Configuration

Everything is configured through environment variables prefixed with
`OPEN_DRIVE_` (see `crates/core/src/config.rs` — the single
authoritative config/defaults module). No secret or
environment-dependent value is hardcoded.

| Variable | Default | Meaning |
|---|---|---|
| `OPEN_DRIVE_HOST` | `127.0.0.1` | Bind address |
| `OPEN_DRIVE_PORT` | `3000` | HTTP port |
| `OPEN_DRIVE_PUBLIC_URL` | `http://127.0.0.1:3000` | Public base URL for share links (FR-O2) |
| `OPEN_DRIVE_LOG_LEVEL` | `info` | Tracing log filter |
| `OPEN_DRIVE_DATABASE_URL` | `sqlite://data/open-drive.db` | SQLite database |
| `OPEN_DRIVE_BLOB_ROOT` | `data/blobs` | Content-addressed blob store |
| `OPEN_DRIVE_STAGING_DIR` | `data/staging` | In-progress tus upload staging |
| `OPEN_DRIVE_FRONTEND_DIST_DIR` | `crates/frontend/dist` | Built frontend to serve |
| `OPEN_DRIVE_SECRET_KEY` | *(ephemeral, generated)* | Token signing secret — **set this in production** |
| `OPEN_DRIVE_PAGE_SIZE_DEFAULT` | `100` | Default list page size (max 1000) |
| `OPEN_DRIVE_UPLOAD_JWT_LIFETIME_SECS` | `600` | Upload-JWT lifetime, 5–15 min (FR-E4) |
| `OPEN_DRIVE_SESSION_EXPIRY_SECS` | `2592000` | Web session expiry (30 days) |
| `OPEN_DRIVE_VERSION_RETENTION_COUNT` | `10` | Versions kept per file (D2) |
| `OPEN_DRIVE_ACTIVITY_RETENTION_DAYS` | `180` | Activity-log retention (D3) |
| `OPEN_DRIVE_JPEG_QUALITY_DEFAULT` | `85` | Balanced-preset JPEG quality |
| `OPEN_DRIVE_PNG_OPTIMIZATION_DEFAULT` | `2` | Balanced-preset PNG optimisation level |
| `OPEN_DRIVE_KEEP_ORIGINAL_DEFAULT` | `true` | Keep original alongside compressed copy (D8) |
| `OPEN_DRIVE_STRIP_METADATA_DEFAULT` | `true` | Strip metadata on re-encode |
| `OPEN_DRIVE_TUS_UPLOAD_EXPIRY_SECS` | `86400` | tus session expiry (24 h) |
| `OPEN_DRIVE_DB_BUSY_TIMEOUT_SECS` | `5` | SQLite busy timeout |
| `OPEN_DRIVE_DB_MAX_CONNECTIONS` | `5` | SQLite pool size |
| `OPEN_DRIVE_JOB_POLL_INTERVAL_SECS` | `5` | Background-job poll interval |
| `OPEN_DRIVE_JOB_CONCURRENCY_COMPRESS` | `2` | Max concurrent image encodes |
| `OPEN_DRIVE_SMALL_UPLOAD_MAX_BYTES` | `104857600` | Single-request upload cap (100 MiB) |
| `OPEN_DRIVE_SHARE_DEFAULT_EXPIRY_DAYS` | `30` | Default share-link expiry |

## Layout

```
crates/core/        Shared core: config, errors, SQLite, blob store,
                    hashing, auth helpers, job queue, audit writer
crates/server/      `open-drive` binary: axum server, /healthz, /api/v1 API
crates/frontend/    Leptos CSR web UI (English + Arabic, RTL)
migrations/         Numbered SQLite migrations (sqlx)
tests/e2e/          Playwright end-to-end tests
```

## API (MVP sketch)

Base: `/api/v1/`. Cursor pagination everywhere (`page_size` default 100,
max 1000, opaque `next_page_token`). See `docs/03` in the project Drive
folder for the full sketch; endpoints land stream by stream.

## Contributing

See `CONTRIBUTING.md`. In short: run `cargo fmt`, `cargo clippy
--workspace --all-targets -- -D warnings`, `cargo test --workspace`,
and read the Technical Requirements §6 compliance rules before writing
code — no magic numbers, no hardcoded user-facing strings, no hardcoded
hosts/paths/secrets, one central config module, data separate from code.

## Licence

Apache-2.0. See `LICENSE`.
