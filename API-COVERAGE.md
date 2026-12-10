# API coverage — doc 03 §5 endpoint list vs. streams (Stream 6)

Project: Open Drive (OSP-2026-005), MVP 0.1.0. Written by Stream 6
(search + SDK + embeddable integration) on 2026-12-08, from doc 03 §5
and doc 04 §§3.2–3.11, checked against what was actually present in
staging (`hidden_files/build/`) at the time of writing. Staging was
mid-flight when this was written — several streams were landing files
concurrently — so the "Observed in staging" column is a timestamped
observation, not a final verdict. **Re-verify at assembly.**

Ownership key: §3.2 = Stream 2 (auth, API keys, tokens); §3.3 =
Stream 3 (files, folders, tus, versions); §3.4 = Stream 4
(compression, media); §3.5/§3.6/§3.7 = Stream 5 (sharing, comments,
activity); §3.9 = Stream 6 (search, this stream); §3.10 = Stream 6
(embeddable integration: SDK, CORS, postMessage, CSP); §3.11 =
Stream 7 (web UI).

Conventions every endpoint must honour (FR-E1/E2, checked where the
endpoint is mine; otherwise the owning stream's responsibility):
- Cursor pagination everywhere (`page_size` default 100, max 1000,
  opaque `next_page_token`); offset/limit pagination is forbidden.
- Invalid `page_token` → `422 validation_failed`
  (`pagination.invalid_token`); the client restarts pagination from the
  first page (the `reset` semantics of FR-E2).
- `202` for async completion/processing; `409` on offset mismatch or
  version conflict; `413` on declared oversize.
- Errors are machine-readable codes only (`code` + `message` key),
  never internal detail, never a secret (NFR-S6).
- Authorisation is enforced server-side on every endpoint (NFR-S3).

## Endpoint table

> Pre-Phase-1 assembly notes (Stream 6, 2026-12-08): every row
> below is written against the old `/v1` prefix, which was the only
> prefix at the time. The `/v1` mount was removed in Phase 1,
> Batch 6 (2026-12-10, atomic cutover, no alias) — the live API is
> `/api/v1` only (see the Phase 1 sections below). Do not read a
> `/v1` row as a live endpoint.

| Endpoint | Owner | Observed in staging | Notes |
|---|---|---|---|
| `POST /v1/auth/register` | §3.2 (Stream 2) | Service present (`services/auth_service.rs`); route file not yet landed | |
| `POST /v1/auth/login` | §3.2 (Stream 2) | Service present; route file not yet landed | Failed logins rate-limited + logged (FR-A4) |
| `POST /v1/auth/logout` | §3.2 (Stream 2) | Service present; route file not yet landed | Server-side session revocation (FR-A3) |
| `PATCH /v1/users/me` | §3.2 (Stream 2) | Service present (`UpdateProfilePatch`); route file not yet landed | Incl. compression preset + settings |
| `GET /v1/users/me/quota` | §3.2 (Stream 2) | Service present (`QuotaInfo`); route file not yet landed | Current versions only (FR-V4) |
| `POST /v1/tokens/upload` | §3.2 (Stream 2) | Service present (minting + `UploadClaims` with `api_key_id`); route file not yet landed | 5–15 min JWT, one folder + operations (FR-E4). See G-5. |
| `GET /v1/files` | §3.3 (Stream 3) | Service present (`services/files.rs`); route file not yet landed | `?parent_id&category&page_size&page_token&q&order_by`; category filter is the filtered-views query (§3.8, no separate endpoint) |
| `GET /v1/files/{id}` | §3.3 (Stream 3) | Service present; route file not yet landed | `?fields=` sparse fieldset where cheap |
| `GET /v1/files/{id}/content` | §3.3 (Stream 3) | Service present; route file not yet landed | Range: `206` / `416`, ETag, `If-Range` (FR-F4) |
| `POST /v1/files` | §3.3 (Stream 3) | Service present (`finalize_upload`); route file not yet landed | Small-file multipart; `Idempotency-Key` — see G-2 |
| `PATCH /v1/files/{id}` | §3.3 (Stream 3) | Service present; route file not yet landed | Rename/move with `base_version`; stale → `409` (FR-F5) |
| `DELETE /v1/files/{id}` | §3.3 (Stream 3) | Service present; route file not yet landed | Trash; `?permanent=true` (FR-F6) |
| `GET /v1/files/{id}/versions` | §3.3 (Stream 3) | Service present (`services/versions.rs`); route file not yet landed | |
| `POST /v1/files/{id}/versions/{version_id}/restore` | §3.3 (Stream 3) | Service present; route file not yet landed | |
| `POST /v1/uploads` | §3.3 (Stream 3) | Service present (`services/files.rs` tus paths); route file not yet landed (`services/tus` declared in `services/mod.rs` but `tus.rs` absent from disk) | tus creation; `Upload-Length` / `Upload-Metadata`; `413` on declared oversize (G-2 for idempotency) |
| `PATCH /v1/uploads/{id}` | §3.3 (Stream 3) | As above | Chunk; `409` on offset mismatch (FR-E2) |
| `HEAD /v1/uploads/{id}` | §3.3 (Stream 3) | As above | Resume offset (FR-F2) |
| `DELETE /v1/uploads/{id}` | §3.3 (Stream 3) | As above | Termination / cancel (FR-F2) |
| `POST /v1/shares` | §3.5 (Stream 5) | Route + service present (`routes/shares.rs`, `services/shares.rs`) | |
| `GET /v1/shares/{token}` | §3.5 (Stream 5) | Route + service present | Public metadata |
| `POST /v1/shares/{token}/unlock` | §3.5 (Stream 5) | Route + service present | Password check → share session |
| `PATCH /v1/shares/{id}` | §3.5 (Stream 5) | Route + service present | Not in the doc 03 §5 sketch; Stream 5 added it (label/visibility/expiry/limit changes) — no gap, superset |
| `DELETE /v1/shares/{id}` | §3.5 (Stream 5) | Route + service present | Instant revoke (FR-S2) |
| `GET /s/{token}/preview` | §3.5 (Stream 5) | Route + service present (JSON for the frontend route) | Preview embed (FR-S4/E6); CSP override — see G-7 |
| `GET /v1/files/{id}/comments` | §3.6 (Stream 5) | Service present (`services/comments.rs`); route file not yet landed (`routes/mod.rs` declares `comments`, file absent) | |
| `POST /v1/files/{id}/comments` | §3.6 (Stream 5) | Service present; route file not yet landed | Top-level comment |
| `POST /v1/files/{id}/comments/{comment_id}/replies` | §3.6 (Stream 5) | Service present; route file not yet landed | Reply; `{"action": "resolve" \| "reopen"}` (FR-M3) |
| `PATCH /v1/files/{id}/comments/{comment_id}` | §3.6 (Stream 5) | Service present; route file not yet landed | Author-only edit, sets `edited_at` |
| `DELETE /v1/files/{id}/comments/{comment_id}` | §3.6 (Stream 5) | Service present; route file not yet landed | Soft delete / tombstone (FR-M4) |
| `GET /v1/files/{id}/activity` | §3.7 (Stream 5) | Service present (`services/activity.rs`); route file not yet landed (`routes/mod.rs` declares `activity`, file absent) | Per-file timeline (FR-L1/L5) |
| `GET /v1/activity` | §3.7 (Stream 5) | Service present; route file not yet landed | Filters: actor/action/file/date (FR-L6) |
| `GET /v1/activity/export?format=csv\|json` | §3.7 (Stream 5) | Route file not yet landed; service surface not verified | Admin-only; exporting writes an audit event (FR-L7) |
| `GET /v1/search?q=…&page_size=…&page_token=…` | §3.9 (Stream 6) | **Done in staging**: `services/search.rs`, `services/extraction.rs`, `routes/search.rs`, `tests/search_api.rs`, migration `0013_search_fts_stored_content.sql` | FTS5, BM25 name-weighted 10×, sanitised MATCH, SQL-scoped (FR-Q1–Q4). See the Stream 6 report for the contentless→stored-content migration. |
| `GET /healthz` | §3.1 (foundation) | Present (`app.rs`) | `{"status":"ok"}` |

## Gaps and cross-stream contracts (Stream 6 findings)

- **G-1 — `GET /v1/uploads/{id}` (upload status) is missing from
  doc 03 §5, and the SDK needs it.** After the final tus chunk the
  server processes the upload asynchronously (FR-E2), so the durable
  file id does not exist yet. The SDK polls `GET /v1/uploads/{id}`
  expecting `{ status, file_id }` (`completed` → `file_id`,
  `failed`/`expired` → error). Owner: Stream 3 (tus). Alternative the
  SDK already supports: Stream 3 sends an `X-OpenDrive-File-Id`
  header on the final `PATCH` when the file id is already known, and
  the SDK completes without polling. Either one closes the gap; the
  status endpoint is the preferred one (it also serves the web UI's
  upload progress). The E2E test for the live flow is skipped until
  this lands.
- **G-2 — Idempotency keys on upload creation: PENDING, not verified.**
  The schema supports it (`uploads.idempotency_key` + unique index on
  `(owner_id, idempotency_key)`, migration 0011) and the Leptos
  frontend already sends an `Idempotency-Key` header on tus creation.
  But no server-side handling was found in staging: `routes/tus.rs`
  has not landed and `services/files.rs` contains no idempotency
  handling. Stream 6 did **not** fill this gap (upload creation is
  Stream 3's). At assembly, verify Stream 3's creation handler
  returns the existing session (same upload id, same offset) when the
  key repeats, instead of creating a second session; a repeated key
  with a different payload is a `409`. AC24 depends on it.
- **G-3 — API-key management endpoints are not in doc 03 §5.**
  `auth_service.rs` implements key creation internally
  (`key_hash = sha256_hex(raw_key)`, shown once, revocable), but no
  route for creating / listing / revoking keys was observed in
  staging, and doc 03 §5 lists no such endpoint. An embedder cannot
  obtain a key without one. Owner: Stream 2 (route) — confirm the
  route exists or add it (`POST /v1/api-keys` + `DELETE
  /v1/api-keys/{id}` at minimum). The CORS middleware and the SDK
  assume keys exist; they do not create them.
- **G-4 — Auth principal contract (implemented, needs Stream 2's
  middleware).** `routes/auth.rs` (Stream 5) defines the
  `CurrentUser { id, is_admin }` request extension and the
  `FromRequestParts` extractor returning `401` when absent; the
  search route uses it (`user.as_actor()` → service-layer `Actor`).
  Stream 2's auth middleware must insert exactly this type after
  verifying a session cookie, Bearer JWT, or API key. If Stream 2
  inserts a different principal type, the coordinator renames one
  import — the search handler is the only Stream 6 consumer.
- **G-5 — Upload JWT carries `api_key_id` (confirmed).**
  `auth_service.rs` `UploadClaims` includes `api_key_id: String`
  (alongside `sub`, `folder_id`, `operations`, `kind = "upload"`).
  The dynamic CORS middleware reads that claim (unverified — CORS
  reflection only, never authentication) to resolve the key's origins
  for Bearer requests. No action needed; recorded so a future claims
  change does not silently break CORS.
- **G-6 — API-key hash is SHA-256 hex (confirmed).**
  `auth_service.rs` stores `key_hash = sha256_hex(raw_key)` and looks
  keys up by `WHERE key_hash = ? AND revoked_at IS NULL`. The CORS
  middleware uses the same function and predicate. If Stream 2 ever
  changes the hash scheme, the middleware's lookup must change with
  it.
- **G-7 — Preview CSP override (snippet provided, Stream 5 to apply).**
  The app-wide default is `Content-Security-Policy: frame-ancestors
  'self'` (`security_headers` middleware, Stream 6). The preview
  embed must override it with `frame-ancestors *` — a read-only
  bearer-token embed meant to be framed by whoever holds the link;
  the rationale and the `sandbox="allow-scripts"` embedder guidance
  are in `sdk/README.md`. See the `search-app-rs.md` snippet for the
  exact header lines for Stream 5's `preview_handler`. A per-share
  frame-origin list is a v0.2 hardening item (the `shares` table has
  no origins column).
- **G-8 — `fields` sparse responses are per-endpoint, not central.**
  Doc 03 §5 promises `fields` "where cheap". No shared implementation
  was observed; each stream implements it on its own endpoints. The
  search endpoint returns a fixed field set (documented in
  `routes/search.rs`) and does not support `?fields=` in the MVP.
- **G-9 — Staging is mid-flight: re-verify before assembly.**
  At the time of writing: `services/mod.rs` declares `pub mod tus`
  but `tus.rs` is absent from disk; `routes/mod.rs` declares
  `activity` and `comments` but those route files are absent;
  `crates/core/src/lib.rs` has no `pub mod services` yet (Stream 3's
  snippet adds it); `crates/server/tests/` is empty (Stream 5's
  `routes/auth.rs` references a `tests/common.rs` that does not exist
  yet). None of these is Stream 6's to fix; the coordinator should
  re-list the tree at assembly.
- **Migration version collision (blocks everything until fixed).**
  Six files share version `0013`: `0013_auth_sessions.sql`,
  `0013_compression_reports.sql`, `0013_files_folders_trash.sql`,
  `0013_search_fts_stored_content.sql` (Stream 6),
  `0013_stream5_notifications.sql`, `0013_stream5_share_sessions.sql`.
  sqlx rejects duplicate migration versions, so `Db::connect` (and
  every test that calls it, including Stream 6's) fails until the
  coordinator renumbers them to distinct versions in dependency
  order. Stream 6's migration must run after 0008 (it replaces the
  table 0008 created) and is otherwise order-independent.

## Error / consistency conventions (FR-E2) — where each is honoured

| Convention | Honoured by |
|---|---|
| Idempotency keys on upload creation | Stream 3 — **pending verification (G-2)** |
| `202` async completion/processing | Stream 3 (upload finalisation); Stream 4 (compression jobs); Stream 6 (extraction is a background job — the upload response never waits for it) |
| `409` offset mismatch | Stream 3 (tus PATCH) |
| `409` version conflict | Stream 3 (rename/move `base_version`; version-number race in `finalize_upload`) |
| `413` declared oversize | Stream 3 (tus `Upload-Length` > `TUS_MAX_UPLOAD_BYTES`; multipart > `SMALL_UPLOAD_MAX_BYTES`); SDK surfaces it as `upload_too_large` |
| Cursor `reset` semantics | All list endpoints: invalid token → `422` (`pagination.invalid_token`); client restarts without a token. Search implements it; Stream 5's activity routes use the same foundation key |
| Upload lifecycle `created → uploading → processing → completed \| failed \| expired` | Stream 3 (uploads table + tus routes); durable `File` only after processing succeeds (FR-E2, verified in Stream 3's `finalize_upload`) |
| No half-transferred `File` visible | Stream 3 (`GET /files/{id}` only returns post-finalisation rows) |

## Assembly addendum (2026-12-08, coordinator)

All streams landed and the tree was assembled and pushed as MVP 0.1.0.
The gaps above resolve as follows (verified against the assembled tree):

- **G-1 — RESOLVED.** `GET /v1/uploads/{id}` added (`routes/tus.rs`,
  `get_upload_handler`): returns `{id, status, file_id, upload_length,
  upload_offset}`. Migration `0019_uploads_file_id.sql` adds
  `uploads.file_id`; the tus completion path sets it from
  `finalize_upload`'s `CompletedUpload.file_id`. The SDK live E2E test
  (`tests/e2e/sdk.spec.ts`) was un-skipped at assembly (see below).
- **G-2 — RESOLVED.** Idempotency is enforced server-side in
  `services/tus.rs`: `create_upload` replays an existing session for a
  repeated key (same upload id/offset) and rejects a different payload
  with `409`; the route reads the `Idempotency-Key` header.
- **G-3 — RESOLVED.** `POST /v1/api-keys`, `GET /v1/api-keys`,
  `DELETE /v1/api-keys/{id}` exist in `routes/auth_api.rs`.
- **G-4 — RESOLVED.** Stream 2's `auth_middleware` inserts exactly
  `CurrentUser { id, is_admin }` (from `routes/auth.rs`) and is layered
  on the whole router; it never rejects, so public routes are
  unaffected.
- **G-5/G-6 — confirmed, unchanged.**
- **G-7 — RESOLVED.** `preview_handler` (`GET /s/{token}/preview`)
  returns its own `Content-Security-Policy: frame-ancestors *`.
- **G-8 — unchanged (documented limitation).** No central `?fields=`
  support in 0.1.0; search returns a fixed field set.
- **G-9 — RESOLVED.** The tree is complete: all route/service files
  landed, `lib.rs` declares `pub mod services`, all 10 route modules
  are declared, `crates/server/tests/` holds the integration suites.
- **Migration collision — RESOLVED.** Renumbered to 0013–0018 in
  dependency order (auth_sessions, stream5_notifications,
  stream5_share_sessions, files_folders_trash, compression_reports,
  search_fts_stored_content), plus 0019 (uploads.file_id).

Endpoints added at assembly beyond doc 03 §5 (all in the assembled
tree, all covered by the frontend/E2E): `GET /v1/uploads/{id}`,
`GET /v1/files/{id}/shares`, `POST /v1/shares/{token}/upload`,
`GET /s/{token}/content`, `POST /v1/files/{id}/comments/read`,
`GET /v1/files?trash=true`, `GET /v1/files/{id}/content?variant=`.
All route modules register full `/v1/...` paths and are merged at the
top level of the router (no `/v1` nest). — *Superseded by the Phase 1
dual mount below (2026-12-09): route modules now register relative
paths and are mounted under both `/v1` and `/api/v1`.*

## Phase 1 — `/api/v1` mount, envelope, and new endpoints (2026-12-09)

The API was mounted twice (`app::build_router`): under `/v1` with the
current bare-body responses untouched, and under `/api/v1` with the
`{data, meta}` / `{error}` envelope applied by
`routes::envelope::api_envelope` (Phase 1 item 1.1). Every shared
route existed under both prefixes with the same resource paths
(`files`, `favorites`, `search`, `activity`, `shares`, `uploads`, …);
the full rename to the spec's resource names (`files` → `nodes`,
`users/me` → `me`) landed as Batch 1.5 below (backend only at the
time; Batch 5 switched the frontend, SDK and e2e to `/api/v1`).
Batch 6 (2026-12-10) deleted the `/v1` mount entirely — atomic
cutover, no alias — so the live API is `/api/v1` only. The public
share-embed routes (`/s/{token}/preview`, `/s/{token}/content`) live
outside the prefix. The tus creation `Location` header is built
under `/api/v1` (`/api/v1/uploads/{id}`); the old prefix sniffing
that chose between `/api/v1` and `/v1` went with the mount.

Envelope (on `/api/v1` only): success `{data: <body>, meta:
{request_id, …}}`; paginated bodies unwrap into `data` (items/rows)
with the pagination keys in `meta` (`next_cursor`/`has_more` come
from the paginated shape). Error `{error: {code, message, details,
request_id}}` — `details` only for `validation_failed`, carrying
`{"detail": <message_key>}`. `X-Request-Id` is echoed on every
`/api/v1` response (incoming header, or generated). Non-JSON bodies
(downloads, thumbnails, folder ZIPs, CSV export, tus bodies), 204s
and `Content-Disposition: attachment` responses pass through
unchanged. `/v1` responses are byte-identical to before.

New `/api/v1`-only endpoints (`routes::api_v1`):

| Endpoint | Item | Notes |
|---|---|---|
| `POST /api/v1/nodes/{id}/move` | 1.6 | Body `{"parent_id": <folder id \| null>, "base_version": n}`; `null` = root. No-op when already in the target folder. Returns the moved node, enriched like `GET /files/{id}`. |
| `GET /api/v1/nodes/{id}/path` | 1.6 | Breadcrumb: root folder first, the node itself last. |
| `GET /api/v1/activity/{id}` | 1.7 | One log event; non-admins see only their own rows, otherwise `NotFound`. |
| `GET /api/v1/shares` | 1.8 | The caller's own share links only (even for admins), newest first by default; cursor-paginated, `order=asc\|desc`. |
| `GET /api/v1/jobs/{id}` | 2.7 | One of the caller's own background jobs (`JobDto`: `id`, `kind`, `status`, `attempts`, `max_attempts`, `next_retry_at_ms`, `last_error`, `created_at_ms`, `updated_at_ms`); another user's job — or an owner-less system job — is `NotFound`. |
| `GET /api/v1/jobs` | 2.7 | The caller's own background jobs only, newest first by default; cursor-paginated, `order=asc\|desc`, optional `status` filter validated against `JobStatus` (`pending` / `running` / `failed` / `dead` / `completed`). |

Other Phase 1 behaviour changes (both prefixes):

- Node DTOs (1.4): `FileDto` gains `kind: "file"`, canonical
  `mime_type` (legacy `detected_mime`/`extension_mime` kept),
  `checksum` + `checksum_algorithm: "blake3"`, `thumbnail_url`
  (relative `files/{id}/thumbnail?size=256`, images only),
  `is_favorite`, and `capabilities` (8 booleans). `FolderDto` gains
  `kind: "folder"`, `child_count` (direct live children), `size_bytes`
  (subtree aggregate of live files' current versions), and
  `capabilities`. Listings and single-item responses are enriched.
- Sort/order (1.5): `sort`/`order` on the files listing
  (`created_at`/`updated_at`/`name`/`size`), favorites
  (`favorited_at`/`created_at`/`updated_at`/`name`/`size`), activity
  log and per-file timeline (`occurred_at`), comments, notifications,
  API keys and per-file shares (`created_at`), versions (`version`).
  Search gains `scope` (`all` / `folder`, `parent_id` alone implies
  folder scope), `kind` (`image`/`audio`/`video`/`other`), and `sort`
  (`relevance` default / `updated_at` / `name` / `created_at`). Search
  results are files only (folders are Phase 3). Activity log and
  export gain `category`/`target_type` filters (1.7; `category` was
  silently ignored before).
- Downloads (1.12): `GET /files/{id}/content?download=1` (and
  `GET /s/{token}/content?download=1`) returns
  `Content-Disposition: attachment`; without it the response stays
  inline with no `Content-Disposition` header, so media preview and
  playback are unaffected. Folder ZIPs are always attachments.
- Favorites (1.13): the list orders by `favorites.created_at DESC`
  (was file creation order).

**Upload-JWT tus auth (coordinator fix, found while un-skipping the
SDK test).** No tus handler accepted a minted upload JWT: all five
took `CurrentUser`, which `verify_api_jwt` deliberately never
inserts for `kind = "upload"` tokens, so the whole SDK flow 401d on
its first call. `routes/tus.rs` now resolves the caller via
`resolve_tus_caller` (upload JWT first, `CurrentUser` second); the
token binds the upload to one folder (`?folder_id=` must agree with
it); the destination folder resolves as `?folder_id=` →
`parent_id` metadata key → token binding → root. The service layer's
owner checks apply to upload-JWT callers unchanged. Covered by six
new tests in `crates/server/tests/tus_api.rs` and by the un-skipped
live SDK E2E test.

## Phase 1 Batch 1.5 — `/api/v1` resource renames (2026-12-09)

The `/api/v1` surface now matches the spec (doc 12 §2). `/v1` keeps
every current path and byte-identical behaviour (the frontend still
calls it); only `/api/v1` was renamed. The mounts are built
separately in `app::build_router`: the legacy modules mount under
`/v1`, while `/api/v1` merges `routes_auth_api::routes_api_v1`,
`routes::files::routes_api_v1`, the unchanged modules, and
`routes::api_v1` (renamed resources), under the envelope middleware.

Renames (old `/api/v1` path → new path; the old path no longer
exists under `/api/v1`):

| Old `/api/v1` path | New `/api/v1` path | Notes |
|---|---|---|
| `GET /api/v1/users/me` | `GET /api/v1/me` | DTO unchanged, opaque `settings` JSON kept; no avatar field exists anywhere, none invented. |
| `PATCH /api/v1/users/me` | `PATCH /api/v1/me` | Same DTO and flat-settings merge as before. |
| `GET /api/v1/files` | `GET /api/v1/nodes` | Same list (sort/order/pagination, `trash` flag). |
| `GET /api/v1/files/{id}` | `GET /api/v1/nodes/{id}` | Same enriched DTO. |
| `PATCH /api/v1/files/{id}` | `PATCH /api/v1/nodes/{id}` | Rename/move, same `base_version` guard. |
| `DELETE /api/v1/files/{id}` | `DELETE /api/v1/nodes/{id}` | Trash; `?permanent=true` stays a `/v1`-only flag form. |
| `POST /api/v1/files` (JSON folder payload) | `POST /api/v1/folders` | Dedicated folder creation; a JSON body to `POST /api/v1/files` is now `validation_failed` (`upload.invalid_multipart`). |
| `POST /api/v1/files/{id}/restore` | `POST /api/v1/trash/{id}/restore` | Same restore (name-collision handling unchanged). |
| `DELETE /api/v1/files/{id}?permanent=true` | `DELETE /api/v1/trash/{id}` | Same permanent delete: live items are `validation_failed` (`file.not_trashed`); freshly trashed items are 409 until the 30-day retention window passes. |
| — | `GET /api/v1/trash` | Trash view, per-parent like the list (root when `parent_id` is omitted); the `?trash=true` flag form keeps working under `/v1/files`. |
| — | `GET /api/v1/auth/session` | New session introspection: `{user, method, is_admin}` where `method` is `session` / `api_jwt` / `api_key`; 401 with no (or an invalid) credential. No expiry is reported (API-JWT/API-key callers have no session). |
| — | `GET /api/v1/files/{id}/download` | New thin alias for `content` that always forces `Content-Disposition: attachment` (equivalent to `content?download=1`); `?variant=` still applies. |

Kept as-is under `/api/v1` (no rename): `POST /api/v1/files`
(multipart small-file upload), `GET /api/v1/files/{id}/content`,
`/files/{id}/versions` (+ restore), `/files/{id}/thumbnail`,
`/files/{id}/compression`, `/files/{id}/comments…`,
`/files/{id}/activity`, `/files/{id}/shares`,
`/files/{id}/favorite` (PUT/DELETE), favorites, shares (the
`{token}` segment still holds the share id), uploads (tus), search,
activity, notifications, auth flows, API keys, tokens.
Not built in this batch, per doc 12 §2/§4.5:
`/nodes/{id}/children`, PUT-parts upload, `POST …/complete`,
`/api/v1/shared-with-me` (Phase 3), settings endpoints (next batch).

## Phase 1 Batch 2 — typed settings, storage usage, `keep_original` removal (2026-12-09)

Typed settings endpoints (Phase 1 items 1.2, 1.3, 1.11, 1.15).
`GET/PATCH /api/v1/me` now return the typed profile — `locale` /
`theme` as typed fields, no opaque `settings` blob (the Batch 1.5
row above is superseded for `/me`); `GET /v1/users/me` keeps the
blob, byte-identical.

| Endpoint | Notes |
|---|---|
| `GET /api/v1/settings` | `{settings: {locale, theme, compression_preset}}`. Stored server-side in the `users` table (migration 0022 adds `locale` / `theme` columns with CHECK constraints; decision D-05 — one database per deployment, settings follow the user on any device on the same deployment). Defaults `en` / `light` / `balanced`; the migration backfills `locale` from the legacy `settings.language` key where it holds a supported code. |
| `PATCH /api/v1/settings` | Partial update (omitted fields keep their value). Invalid values are 422 with a field detail in `error.details.detail`: `settings.invalid_locale` (not one of `en ar fr es de pt tr ru hi`), `settings.invalid_theme` (not `light` / `dark` / `system`), `settings.invalid_compression_preset`. Session or API JWT only (same rule as the profile patch); API keys may not change account settings. Unknown keys are ignored (forward compatibility). |
| `GET /api/v1/settings/compression` | `{compression: {preset, jpeg_quality, png_level, strip_metadata, future_uploads_only}}`: the preset row plus the user's overrides, resolved and clamped by `resolve_preset` (defaults: balanced → JPEG 85, PNG 2, strip on). `future_uploads_only` is always `true` — settings apply to future uploads only (decision D-11); saving settings never re-encodes existing files. |
| `PUT /api/v1/settings/compression` | Any subset may be sent; omitted fields keep their stored value and the full resolved settings are returned. Invalid values are 422 with a field detail: `settings.invalid_jpeg_quality` (60–95), `settings.invalid_png_level` (0–6), `settings.invalid_strip_metadata`, `settings.invalid_compression_preset`. Overrides stay in `users.settings` JSON (top-level keys, the storage `resolve_preset` already reads); a preset change updates the `users.compression_preset` column. Session or API JWT only. |
| `GET /api/v1/storage/usage` | `{storage: {used_bytes, versions_bytes, by_category, calculated_at}}` — live aggregates, used-only: no `quota_bytes`, no `total_bytes`, no plan/upsell fields (no "100 GB" anywhere). `used_bytes` and `by_category` count current versions only (the quota rule); `by_category` keys are the stored `files.category` strings (`image` / `video` / `audio` / `other`); `calculated_at` is epoch-ms at query time. |
| `GET /api/v1/users/me/quota` | **Removed** — 404 under `/api/v1` (nothing consumed `/api/v1` yet). `GET /v1/users/me/quota` keeps working, byte-identical. |

Item 1.11 — the `png_level` validation bypass is fixed:
`validate_setting_value` checked a key named `png_optimization`
while the route merges the flat field as `png_level` and the
compression service reads `png_level`, so a `png_level` of 99 saved
via `PATCH /v1/users/me` bypassed range validation entirely (it fell
into the validator's pass-through for unknown keys). Both spellings
are validated now (0–6). `resolve_preset` also clamps on read, so a
value stored before the fix can never reach a job out of range.

Item 1.15 — `keep_original` is removed/hidden (decision D-11: the
`false` branch is a no-op, so the dead toggle goes; no replacement
flow is built in this batch): no `/api/v1` endpoint accepts or
stores it — `PATCH /api/v1/settings`, `PUT
/api/v1/settings/compression` and `PATCH /api/v1/me` reject it with
422 `settings.keep_original_removed`; a stored key is dropped when
compression settings are next written. The behaviour stays: the
original is always kept. The legacy `PATCH /v1/users/me` still
accepts the key (byte-identical `/v1`); the frontend Settings page
no longer shows the toggle and states that the original is always
kept. The `keep_original` column default / preset rows are untouched
— they describe the always-kept behaviour, not a user choice.

Covered by `crates/server/tests/api_v1.rs` (15 → 19 tests): typed
settings get/patch incl. every validation error and the
`keep_original` rejection, typed `/me` patch + blob absence (the
Batch 1.5 `/me` test was updated to assert the typed shape),
compression get/put incl. preset-row vs override precedence and the
1.11 regression through the legacy `PATCH /v1/users/me` path, and
storage usage shape + live aggregation after a real upload +
`/api/v1/users/me/quota` 404 vs `/v1` 200. Not built in this batch:
frontend startup-load of the server locale/theme (the
frontend-switch batch's job), CSRF (1.9), rate limits (1.10), dedup
(1.14).

## Phase 1 Batch 3 — CSRF protection + upload/search rate limits (2026-12-09)

Item 1.9 — CSRF protection for cookie-authenticated mutations
(double-submit cookie; `crates/server/src/routes/csrf.rs`, constants
in `crates/core/src/config.rs`: `CSRF_COOKIE_NAME =
"open_drive_csrf"`, `CSRF_HEADER_NAME = "x-csrf-token"`,
`CSRF_TOKEN_BYTES = 32`, hex-encoded to 64 chars). The token is
random, not a secret, and never logged. Rules: safe methods
(GET/HEAD/OPTIONS) are never challenged; unauthenticated requests
pass through (the handler answers 401 itself); Bearer API-JWT /
API-key callers are never challenged (they are not ambient
credentials); a session caller that also presents an `Authorization:
Bearer …` or non-empty `X-API-Key` header is exempt too (the header
proves the caller is not a confused deputy — a cross-site page
cannot set those headers without a CORS preflight the server would
refuse). Only a cookie-authenticated mutation with no explicit
credential must send `X-CSRF-Token` equal to the `open_drive_csrf`
cookie. Missing/invalid/mismatched token → 403 `csrf_failed`, the
message is the code itself (missing vs wrong is
indistinguishable). The middleware mints a fresh CSRF cookie on the
response when a cookie-authenticated request arrives without a
well-formed cookie — on safe methods (healing sessions created
before CSRF landed, e.g. app startup `GET /v1/users/me`) and on the
403 itself, so the client can read it and retry. Cookie: `Path=/`,
`SameSite=Lax`, `Max-Age` = session expiry, `Secure` only when the
public URL is `https`, deliberately NOT `HttpOnly` (the frontend
must read it). Login/register set the CSRF cookie alongside the
session cookie; logout clears both. `X-CSRF-Token` was added to the
CORS allow headers. The layer sits on both the `/v1` and `/api/v1`
nests, outside the envelope middleware, so a CSRF rejection under
`/api/v1` is enveloped as `{error: {code: "csrf_failed", …}}`.
`CurrentUser` gained a `method: AuthMethod` field so the middleware
knows which credential authenticated the caller; the test-only auth
middleware reads `x-test-auth-method` (`session` / `api_jwt` /
`api_key`, default `api_jwt`), so existing mutation tests modelling
API clients are not CSRF-challenged. Frontend:
`crates/frontend/src/api.rs` reads the cookie and auto-adds the
header on mutating calls in both fetch choke points (`fetch_raw`
and `fetch_response`, so the tus client is covered too);
`error.csrf_failed` was added to all 9 locales (266 keys each).
E2E: `tests/e2e/helpers/api.ts` gained `csrfHeaders(request)`
(reads the cookie from the Playwright storage state), used by
`uploadViaApi` and `createShareViaApi`; `sdk.spec.ts` and
`upload.spec.ts` pass it on their cookie-authenticated mutations
(the SDK's upload-JWT calls are exempt, unchanged). `loginViaApi`
and `registerViaApi` send it too: after `registerViaApi` the
context already holds a session cookie, so a bare login POST would
be a cookie-authenticated mutation without a token — that was the
one e2e failure on the first CI run for this batch (run
48411600066: `upload.spec.ts:32` tus resume, `login failed: 403
csrf_failed`); the frontend fetch layer sends the token on login
the same way, so the helpers now do as well.

Item 1.10 — upload-create and search rate limits, enforced
per user. Upload creation: the already-defined constants
`UPLOAD_CREATE_RATE_LIMIT_MAX = 60`,
`UPLOAD_CREATE_RATE_LIMIT_WINDOW_SECS = 3600` (60/hour) are now
enforced; search: new constants
`SEARCH_RATE_LIMIT_MAX_ATTEMPTS = 120`,
`SEARCH_RATE_LIMIT_WINDOW_SECS = 60` (120/minute — generous for
interactive use, the search box debounces ~300 ms, yet low enough
to blunt FTS abuse). Enforcement is handler-level, on a separate
`AppState.api_rate_limiter` (`RateLimiter::try_acquire` is atomic
check+record under one lock, so concurrent requests cannot both
slip through the last slot; `retry_after_secs` reports the ceiling
of the wait until the oldest attempt leaves the window): tus
creation (`POST /v1/uploads` and `/api/v1/uploads`), multipart
upload (`POST /v1/files`, `POST /api/v1/files`) — folder creation
does NOT count, anonymous share file-drop does NOT count — and
`GET /v1/search`, `GET /api/v1/search`, checked before any FTS
work. The key is the user id (`upload_create:{user_id}` /
`search:{user_id}`), so an upload-JWT creation counts toward the
same budget as the session/API-key caller of the same user, and
login/register budgets (the separate `auth_rate_limiter`) never
interfere. A request over budget → 429 `rate_limited` with a
`Retry-After` header (≥ 1 second); the budget is per request, not
per success, so a request failing validation still consumes it.
E2E suites were not changed for the limits: each e2e test registers
a fresh user, so per-user budgets are separate, and no suite comes
near 60 uploads or 120 searches per user.

Covered by `crates/server/tests/csrf_api.rs` (8 tests): cookie
mutation without token → 403 `csrf_failed`; matching token → 201;
mismatch / header-only / cookie-only → 403; safe GET needs no token
and mints a 64-hex cookie that then works for a mutation; Bearer
mutation without token → 201; explicit `X-API-Key` exempts a
session caller; `/api/v1/folders` without token → enveloped 403
`{error: {code: "csrf_failed"}}` with `request_id`; and a
real-auth end-to-end (no test middleware): register sets both
cookies, cookie mutation without token → 403, with token → 201,
Bearer + cookie without token → 201, logout clears both cookies.
Covered by `crates/server/tests/rate_limit_api.rs` (4 tests): tus
creation 60× 201 then 61st → 429 `rate_limited` + `Retry-After`
≥ 1, other user still 201; multipart 60× 201 then 61st → 429 +
`Retry-After`; search 120× 200 then 121st → 429 + `Retry-After`
≥ 1, other user still 200; upload-JWT creation counts toward the
same user budget (budget spent as the session caller, then a JWT
creation → 429).

Handoff (resolved in Batch 5): `/api/v1/auth/session`,
`/api/v1/auth/login` and `/api/v1/auth/register` still return the
legacy `UserProfile` with the opaque settings blob (only `/me` was
typed in Batch 2). The frontend handles it by fetching `/me` for
the typed profile after login/register/session and never reading
locale/theme/compression from the blob.

Unmatched `/api/v1/*` paths now answer 404
`{error: {code: "not_found", …}}` (enveloped) from a fallback on
the `/api/v1` router, instead of falling through to the SPA
placeholder (which answered 503 `frontend_not_built` with no
frontend build, and would serve `index.html` with one). This is
what makes the renames provable: `GET /api/v1/files/file-1`,
`PATCH/DELETE /api/v1/files/file-1`,
`POST /api/v1/files/file-1/restore` and `GET /api/v1/users/me`
all 404. The one exception is `GET /api/v1/files`, which is 405:
`POST /files` still exists on that path (multipart upload).

Covered by `crates/server/tests/api_v1.rs` (10 → 15 tests): nodes
rename + old paths gone, folders/upload split, trash routes +
`/v1` flag forms, `/me` + session (via a real register → session
cookie), download alias. Two test realities worth knowing: the
seeded fixture rows have no version, so `trash_file` (which writes
a delete-marker version) refuses them with 409 — the trash tests
use real uploaded files; and the seeded `folder-1` IS the owner's
root folder (earliest top-level folder), so it cannot serve as an
"other parent" in per-parent assertions.

## Phase 1 Batch 4 — per-user dedup (2026-12-09)

Item 1.14 — dedup scope fix (FR-V2, decision D-10). The `blobs`
table was keyed by the BLAKE3 hash alone, so two users uploading
identical bytes shared one blob row and one refcount — and an upload
of bytes another user already stored skipped the write and consumed
no quota, leaking the other user's file existence through upload
speed. The dedup key is now `(owner_id, hash)`: each user has their
own blob rows and refcounts. The upload path (`finalize_upload`)
always writes the bytes and always charges the uploader's full quota
— there is deliberately no existence shortcut — so nothing about
another user's files is observable; the per-user row
(`finalize_transaction`) is what dedups, only within one user. The
physical blob store stays content-addressed by hash
(`storage.rs`): two owners' rows may point at the same on-disk
object, but no path or existence signal ever reaches an API
response. `CompletedUpload.deduped` is per-user now (it was never
exposed in an API response, only in the audit event's details).
`gc_blobs` deletes a row when its owner's refcount hits 0, but the
physical object only once NO owner's row references the hash — so
deleting one user's last reference never breaks another user's
downloads. All refcount changes are scoped by owner
(trash/restore markers, version restore, retention pruning,
permanent delete); compression derived blobs belong to the file's
owner, and `compression_reports` carries the owner so its
derived-blob reference stays a real foreign key.

Migration 0023 (`migrations/0023_blobs_per_user_dedup.sql`) rebuilds
`blobs` (new key), `versions` (gains `owner_id`, composite FK
`(owner_id, blob_hash)` → `blobs (owner_id, hash)`) and
`compression_reports` (gains `owner_id`, composite FK
`(owner_id, compressed_blob_hash)` → `blobs (owner_id, hash)`
`ON DELETE SET NULL`). Refcounts are recomputed from the real
references (version rows + compression-report rows), which also
heals any pre-existing drift; unreferenced rows are dropped (the
next `gc_blobs` run would have done the same). The migration runs
`-- no-transaction` with `PRAGMA foreign_keys=OFF/ON` around it,
in five rebuild steps (children without blob references, then
`blobs`, then children with the composite references) so the schema
never holds a malformed foreign key — SQLite validates a foreign
key whenever it resolves one, even with enforcement off, and a child
still referencing `blobs (hash)` after `blobs` gains its new key
fails the migration on a fresh database. A failure midway does NOT
roll back: restore the pre-migration backup, do not retry in place.
`Db::connect` now writes that backup before applying any pending
migration to a non-empty database (`VACUUM INTO
<db-dir>/backups/pre-migration-<epoch-ms>.db`; constants
`DB_BACKUP_DIR_NAME`, `DB_BACKUP_FILE_PREFIX`,
`DB_BACKUP_FILE_SUFFIX` in `config.rs`), runs migrations on a
dedicated single-connection pool (`DB_MIGRATION_MAX_CONNECTIONS =
1`), and fails startup when `PRAGMA foreign_key_check` reports any
violation afterwards. `LocalBlobStore::put` uses a unique temp
filename per call: unconditional writes mean two users can now put
the same hash concurrently, and a shared temp name would let the
writers interleave into one file. No API shape changed; no version
bump (stays 0.2.0); no frontend/e2e change (the e2e
same-file-twice test is same-user, still valid).

Covered by `crates/core/tests/migrations.rs` (new
`migration_0023_splits_global_blobs_per_owner` test): a v0022
database built from the embedded migrations filtered to ≤ 22, with
a globally-shared blob (refcount 3 across two users), a derived
compression blob, and an orphan row — after `Db::connect` the rows
are split per owner with recomputed refcounts
(`(u-a, shared, 2)`, `(u-b, shared, 1)`, `(u-a, derived, 1)`),
the orphan is gone, versions/reports carry their owner's id, the
foreign-key check is clean, and exactly one pre-migration backup
exists holding the old schema and all three old rows. Covered by
`crates/core/src/services/files.rs` (new
`same_bytes_by_two_users_get_separate_blobs`:
two rows, refcounts 2/1, second user's first upload is not a dedup
hit, both can read the bytes; and
`permanent_delete_by_one_user_keeps_other_users_download`:
after user A's permanent delete + GC the row is gone but the
object survives for user B, and after user B's delete + GC the
object is gone) and by `crates/server/tests/files_api.rs` (new
`same_bytes_by_two_users_get_separate_blobs` over HTTP: two blob
rows, refcounts 1/1, second owner downloads byte-identical
content). Test seeds that inserted blob/version rows directly
(`stream4_common::seed_version`, `search_api.rs`,
`extraction.rs`) now pass `owner_id` (the upsert shape matches
`finalize_transaction`).

Handoff (resolved in Batch 5): `/api/v1/auth/session`,
`/api/v1/auth/login` and `/api/v1/auth/register` still return the
legacy `UserProfile` with the opaque settings blob (only `/me` was
typed in Batch 2). The frontend handles it by fetching `/me` for
the typed profile after login/register/session and never reading
locale/theme/compression from the blob.

## Phase 1 Batch 5 — frontend / SDK / e2e switch to `/api/v1` (2026-12-10)

Item 1.1, frontend half. The web UI (`crates/frontend`), the JS SDK
(`sdk/`) and the e2e suite (`tests/e2e/`) now call `/api/v1` only —
no frontend, SDK or e2e code calls `/v1` (verified by repo-wide
grep; the `/v1` backend routes and their tests are untouched — their
deletion is the next batch).

- Envelope: every frontend response is unwrapped from
  `{data, meta}` (pagination cursors from `meta.next_page_token`);
  errors are read as `{error: {code, message, details, request_id}}`
  with a flat-body fallback, and the request id is shown wherever
  the UI already shows an error (including the uploads panel).
- Renames adopted: `/nodes` (list/get/patch/delete),
  `POST /folders`, `/me`, `/trash` + restore/permanent delete,
  `/files/{id}/download` for save-as (inline preview/playback keep
  the content endpoint), `POST /nodes/{id}/move`,
  `GET /nodes/{id}/path` for breadcrumbs (the root segment, named
  `Drive`, is dropped — the root button covers it),
  `GET /api/v1/activity/{id}` (details panel refresh),
  `GET /api/v1/shares` (typed client function; no UI surface yet —
  the Manage-links surface is Phase 4). Node DTO: `kind`,
  canonical `mime_type`, `checksum`, relative `thumbnail_url`
  (API base prepended), `is_favorite`, `capabilities`. Server
  sort/order on the file list (`updated_at`/`name`/`size`); the
  client-side sort stays as a tiebreak.
- Typed settings: the Settings page loads/saves via
  `GET/PATCH /api/v1/settings` and `GET/PUT /api/v1/settings/compression`;
  storage shows used-only usage from `GET /api/v1/storage/usage`
  (no quota/total/plan). STARTUP-LOAD: on login and on shell load
  the server locale/theme (from `/me`) overwrite the localStorage
  fallback (decision D-05); header and settings-page pickers persist
  each change to the server. `keep_original` stays removed.
- Legacy profile handoff (resolved): `/api/v1/auth/session`,
  `/api/v1/auth/login` and `/api/v1/auth/register` still return the
  legacy `UserProfile` with the opaque settings blob. The frontend
  parses the auth response and immediately fetches `/me` for the
  typed profile (`login`/`register` chain `get_me()`; the shell uses
  `load_session()` = `get_session()` then `get_me()`). No new code
  reads locale/theme/compression from the blob.
- One minimal backend fix in this batch: the envelope unwrapped
  paginated bodies only under the `items`/`rows` keys, so the
  comments page (`{threads, unread_count, next_page_token}`) arrived
  as `data: null` with the threads stranded in `meta`. The envelope
  now unwraps `threads` too (unit test
  `success_envelope_unwraps_threads_bodies` in
  `crates/server/src/routes/envelope.rs`).
- SDK: tus creation + status poll moved to `/api/v1/uploads`; the
  status poll unwraps `data` (defensively tolerating a bare body).
- e2e: helpers and specs use `/api/v1` (`/nodes`, `/folders`,
  `/api-keys`, `/tokens/upload`, `/search`) and parse `data`.

Handoff to the `/v1`-deletion batch: the frontend, SDK and e2e no
longer depend on any `/v1` route, so `/v1` can be deleted with its
backend tests. The client trees (`crates/frontend`, `sdk`,
`tests/e2e`) contain no `/v1` reference at all (verified by grep);
the only bare `/v1` mentions left in the repo are historical rows
in this file's endpoint table (§3.2, pre-Phase-1 assembly notes).

## Phase 1 Batch 6 — delete the legacy `/v1` routes (2026-12-10)

Item 1.1 completion: the atomic cutover. The legacy `/v1` mount is
deleted — no compatibility alias, no deprecation window (decision
D-01, doc 12 §4.6 step 5, doc 13 §3).

- Router (`app::build_router`): the dual mount is gone; only
  `/api/v1` is nested. A request to any former `/v1…` path answers
  404 with the bare standard error body (`{"code": "not_found", …}`)
  from an explicit `/v1` + `/v1/*path` catch-all — never the SPA
  fallback (`index.html`, or the `frontend_not_built` placeholder
  when the frontend is not built) and never a 500. The `/api/v1`
  404 fallback (Batch 1.5) is unchanged; `/healthz`, `/readyz` and
  the public `/s/{token}` routes are untouched.
- Legacy registrations deleted: `routes::auth_api::routes` and
  `routes::files::routes` (the `/v1`-only builders) with the
  handlers only they used — the legacy profile handlers
  (`get_me`/`update_me`/`get_quota`, incl. the opaque-settings
  `UpdateProfileRequest`) and the dispatching `create_handler`
  (`POST /v1/files` multipart-or-folder). Every other route
  module's `routes()` was shared by both mounts and now serves
  `/api/v1` only. The tus `Location` no longer sniffs the prefix
  from `OriginalUri`: it is always `/api/v1/uploads/{id}`.
- Backend tests: the `/v1` suites are deleted (`activity_api`,
  `auth_api`, `comments_api`, `favorites_api`, `files_api`,
  `shares_api`, `tus_api`) and the shared `common::test_app`
  harness went with them. The `/api/v1` suites stay and were
  converted: `api_v1.rs` (legacy bare-body comparisons removed,
  setup calls moved to `/api/v1`, plus the new negative test
  `api_v1_legacy_prefix_returns_404` asserting 404 + bare
  `not_found` body for 14 former `/v1` paths), `csrf_api.rs`
  (folder mutations via `POST /api/v1/folders`, enveloped
  assertions), `rate_limit_api.rs` (`/api/v1/uploads`,
  `/api/v1/files`, `/api/v1/search`, enveloped 429 bodies),
  `compression_api`/`media_api` (Stream 4 harness repointed to
  `/api/v1`), and the `search.rs` unit tests (mount + URIs
  repointed). The envelope's `threads` unwrap (Batch 5) is
  untouched and still covered.
- Coverage note: deleting the legacy suites removes their
  dedicated depth (auth register/login/logout flows, multipart
  upload + Range, version/dedup, folder ZIP, tus protocol detail,
  comment/share/activity behaviour) from the suite — the
  `/api/v1` suite covers the same endpoints at the level Batch 1–5
  built it to. Restoring that depth under `/api/v1` is a
  follow-up decision, not part of this batch.
- Docs: this file (§3.2 note + this section), `README.md`
  (Base `/api/v1/`), `CHANGELOG.md` ([0.2.0] entry). Historical
  `/v1` mentions remain only where they are explicitly history:
  this file's §3.2 table, `CHANGELOG.md` history entries,
  `COMPLIANCE.md` §6 (Stream 1 scope), and the applied
  migrations' comments (never edited).
