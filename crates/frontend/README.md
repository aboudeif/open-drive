# Open Drive web UI — Stream 7 notes

Leptos 0.8 CSR single-page app (decision D4), plain CSS, served by the
Rust server from `crates/frontend/dist/` (see `crates/server/src/app.rs`).
Build: `trunk build` (trunk 0.22.2, CI). No Node toolchain.

## Versions (verified 2026-12-08)

| Crate | Pinned | Evidence |
|---|---|---|
| `leptos` | `=0.8.23` | Latest stable 0.8 (docs.rs). 0.9.0 is still RC (`0.9.0-rc1`, 2026-10-31); no stable release, no documented stable axum/trunk story — the 0.8 line is kept deliberately. |
| `leptos_router` | `=0.8.17` | Latest 0.8.x release (docs.rs). |
| `wasm-bindgen` / `js-sys` / `web-sys` / `wasm-bindgen-futures` | `0.2` / `0.3` / `0.3` / `0.4` (caret) | `wasm-bindgen` 0.2.129 / `web-sys` 0.3.106 current Oct 2026; caret so the lockfile resolves the trunk-compatible CLI pairing. Trunk downloads the matching `wasm-bindgen-cli`. |
| `@playwright/test` | `1.65.2` | Latest npm release (2026-12-01); pinned in `tests/e2e/package.json`. |

No `leptos_i18n`: the foundation's JSON locale tables
(`locales/*.json`, `include_str!` in `src/i18n.rs`) are kept and
extended. `leptos_i18n` 0.6.4 would need `build.rs` codegen and its
Leptos 0.8 pairing is unverified; the JSON pattern already satisfies
NFR-I2/NFR-C2. No `gloo-net`: plain `web-sys` fetch, for exact control
over credentials (cookies), tus headers and multipart bodies.

## i18n approach

- Every user-facing string lives in `locales/*.json` (9 locales since
  the 2026-12-09 language round: en, ar, fr, es, de, pt, tr, ru, hi —
  264 keys each, verified equal key sets and equal `{placeholder}`
  sets by `/tmp/check_locales.py` — re-run it after any locale change).
- Components call `tr("key")` / `tr_params("key", &[("name", value)])`
  inside `move ||` closures so a language switch re-renders.
  A missing key renders the key itself (visible, never silent).
- Locale is a `RwSignal<Locale>` in context, persisted to localStorage
  (`open-drive-locale`) and applied to `<html lang>` / `<html dir>`
  (`rtl` for Arabic). Activity rows render from the server's template
  key + params via `api::render_activity_event` (FR-L1/NFR-I3).
- No hardcoded UI strings in components (verified by a literal scan);
  symbols (`×`, `‹`, `›`, `%`) carry locale `aria-label`s.

## tus client (`src/tus.rs`)

- Full resumable client over `web-sys` fetch: creation with
  `Upload-Metadata` (`filename`, `parent_id`), 8 MiB `PATCH` chunks,
  `HEAD` resume, `DELETE` termination, exponential-backoff retry that
  re-reads the offset first (a 409 re-HEADs and retries).
- No per-chunk checksum header is sent. The server's tus checksum
  extension is optional (`Upload-Checksum: sha256 …` accepted per
  chunk); the server always verifies end-to-end integrity after
  promotion (BLAKE3 over staged bytes), so omitting it is safe.
- Small files (≤ 100 MiB) use multipart; larger files use tus; a 413
  from multipart falls back to tus. A tus failure is never silently
  downgraded to a non-resumable upload for a large file (FR-F2).

## Endpoints assumed from doc 03 §5 (contract) and NEEDs

All of doc 03 §5 is implemented as written. These shapes are NOT in
doc 03 §5 and were assumed — assembly status (2026-12-08) follows
each item; **RESOLVED** means the endpoint/shape exists in the
assembled server and the frontend matches it:

- **N1 — OPEN.** No endpoint exposes server limits to the UI.
  Frontend mirrors (`src/constants.rs`, all marked MIRROR) of page
  size, thumbnail sizes, comment cap, JPEG/PNG ranges and the 100 MiB
  multipart cap. NEED: `GET /api/v1/config` (or limits inside
  `GET /api/v1/me`) so the frontend stops duplicating defaults
  (NFR-C4 tension, documented in `constants.rs`).
- **N2 — RESOLVED (Phase 1 Batch 5, 2026-12-10).** `GET /api/v1/trash`
  (trash view); folder creation via `POST /api/v1/folders` with
  `{"kind": "folder", "name": …, "parent_id": …}`;
  `POST /api/v1/trash/{id}/restore` (trash restore); folder listing for
  the move dialog via `GET /api/v1/nodes?parent_id=…` filtering
  `kind == "folder"`; breadcrumbs are healed from the server path
  (`GET /api/v1/nodes/{id}/path`) after each navigation. Move
  destinations are root-level folders only (the dialog lists the
  root listing).
- **N3 — RESOLVED.** `GET /api/v1/files/{id}/thumbnail?size=256|1280`
  (FR-D4).
- **N4 — RESOLVED.** `GET /api/v1/files/{id}/content?variant=compressed`
  (original is the default, FR-F7).
- **N5 — RESOLVED.** `GET /api/v1/files/{id}/shares` (list a file's
  links); `GET /api/v1/shares/{token}` returns a `ShareView` with
  `requires_password`, `role`, `hide_download`, `token`,
  `session_token` and an embedded `file` object;
  `POST /api/v1/shares/{token}/upload` (multipart into a file-drop
  share). Share downloads/previews use the share-scoped
  `GET /s/{token}/content?file_id=…` endpoint.
- **N6 — RESOLVED.** `POST /api/v1/auth/change-password`
  `{"current_password", "new_password"}`.
- **N7 — PARTIALLY RESOLVED.** `POST /api/v1/files/{id}/comments/read`
  `{"last_read_comment_id"}` exists (read marker, FR-M5);
  `GET …/comments` returns
  `{"threads": […], "unread_count": …, "next_page_token": …}` (the
  frontend flattens threads into a flat list); resolve/reopen go
  through the reply endpoint with
  `{"action": "resolve" | "reopen"}` (doc 03 §5's shape, as written).
  **Open:** the server's file list does not send
  `unread_comment_count`, so the per-row comment badge always reads
  `0` (serde default) — the count is only visible on the comments
  page itself. Recorded in doc 07 as a known limitation.
- **N8 — RESOLVED.** tus `Upload-Metadata` keys `filename` +
  `parent_id` (the server honours `parent_id` as the destination
  folder when no `?folder_id=` is given);
  `GET /api/v1/uploads/{id}` returns
  `{"id", "status", "file_id", "upload_length", "upload_offset"}`
  for the completion poll; the tus checksum extension is optional
  (SHA-256 per chunk) and the server verifies end-to-end integrity
  after promotion.
- **N9 — RESOLVED AS FALLBACK.** The server's activity `params`
  are the event details plus `file_name` and `actor_label` — NOT the
  assumed `actor`/`file`/`old`/`new` keys — so rows render via the
  `event_type + file name` fallback (locale templates for the exact
  keys are not used). The timeline groups by the server's `day`
  field; timestamps are epoch-ms.
- **N10 — RESOLVED.** `sdk.spec.ts` is Stream 6's; its live
  mint → upload → `complete` test now runs (un-skipped at assembly).
- **N11 — RESOLVED (UI round, 2026-12-09; backend landed in batch 1,
  commit `c64a190c`).** Video category. The frontend assumes the
  music-endpoint shape: `GET /api/v1/nodes?category=video` returns
  `FileItem` rows with `category: "video"` (and `duration_secs` when
  known); video playback is native `<video controls>` over
  `GET /api/v1/files/{id}/content?variant=original` (Range-capable, FR-F4),
  with a `canPlayType` probe and a download fallback (FR-D5 pattern).
  The backend now has the `Video` category (`media.rs`,
  `?category=video` listing, migration 0020 widening the CHECK), so
  the Videos view is populated.

## UI round notes (Abdullah's 2026-12-09 feedback, points 1–11)

- Files page: tile grid (`FileGrid`/`FileTile` in `file_browser.rs`);
  folders show a folder icon, images their 256 px thumbnail, videos a
  tile with a play overlay, other files a type icon. Trash stays a
  table (`FileTable`/`FileRow`).
- File controls are icon buttons (`components/icons.rs`, one SVG path
  table; each button keeps its text label as an `aria-label`), hidden
  until hover or `:focus-within` on the tile/row (always visible on
  touch: `@media (hover: none)`).
- Uploads: state lives in a context-provided `UploadStore`
  (`upload_zone.rs`); the drop zone stays on the Files page and the
  progress renders in a floating, collapsible `UploadsPanel` in the app
  shell. Progress comes from the real tus `progress` signal in `tus.rs`
  (a 100 ms poll copies it into the entry); multipart uploads render
  an indeterminate bar — never faked progress. No cancel per upload
  exists (none existed before); finished rows can be dismissed.
- Search is a reusable `SearchBox` (`components/search.rs`) embedded
  on Files, Images, Music and Videos (Files is the home page). The
  standalone `/search` route and `pages/search_page.rs` are deleted,
  with the 12×5 s content-refresh loop and its constants — search fires
  on debounced text change only (`SEARCH_DEBOUNCE_MS = 300`).
- Header ends with a gear icon opening a composite settings menu
  (`nav.rs`): language picker, dark-mode toggle, Activity, Settings
  page, sign out. A language icon (cycles locales) and a dark-mode
  icon stay in the header as quick access; everything in the header
  also lives in the menu. The theme is a `data-theme` attribute on
  `<html>` (`src/theme.rs`, persisted to localStorage); the settings
  page and the menu read locales from `i18n::available_locales()`
  (the one place that lists them).
- Activity rows show the day in the group header, the time as `hh:mm`
  (`format_time_hhmm_ms`), and the rendered activity text — which
  contains the username and the file name exactly once
  (`render_activity_event` aliases the server's `file_name` /
  `actor_label` params to the templates' `{file}` / `{actor}`); the
  old separate actor/file spans are removed.
- Language round (batch 3, 2026-12-09): 7 more locales (fr, es, de,
  pt, tr, ru, hi) — 9 total, 264 keys each, wired through
  `i18n::available_locales()` (header cycle, gear-menu picker and
  settings page all read the one list). Polish: spacing/type scales
  and a 44px touch-target token in `styles.css`, consistent alignment
  and hover/focus states, dark-mode shadow override. Logo: a white
  cloud on a rounded blue tile — `assets/favicon.svg` (copied by
  trunk, `<link rel="icon">` + theme-color meta in `index.html`)
  and the same geometry as the `Logo` component in `components/icons.rs`
  next to the brand name in the header. The cloud path is already
  centred in its 48×48 viewBox, so it carries no transform.

## Compliance notes (doc 02 §3)

- C1: all UI numbers are named constants in `src/constants.rs`.
- C2: no hardcoded UI strings (locale files only); error text is
  mapped from stable server codes to `error.*` keys.
- C3: API base is relative (`/api/v1`, same origin); no hosts, ports or
  secrets anywhere. Auth is the session cookie only; share tokens
  appear only in URL paths.
- C4: `src/constants.rs` is the frontend's single defaults module;
  server-mirrored values are marked MIRROR (see N1).
- C5: event categories, share roles and compression presets are data
  in `constants.rs`; the activity catalogue mirrors
  `crates/core/data/event-catalogue.json`.
- Known limits: search-result links go to `/files` (no per-file route
  exists yet); the move dialog lists root folders only; the music
  player's `canPlayType` check uses a fresh probe element.

## Tests

Playwright specs in `tests/e2e/` (see that directory's README in the
spec headers): `upload`, `share`, `comments`, `search`, `views`,
plus the foundation `health` smoke test. They run against the built
server started by the CI e2e job; base URL from `E2E_BASE_URL`
(default `http://127.0.0.1:3000`), never hardcoded in specs.
