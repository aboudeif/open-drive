# Integrating Open Drive in your app

Open Drive is a self-hosted file drive (one Rust binary + SQLite, no
mandatory database server) that you can also use as the file backend
for your own site or app: your code uploads, lists, downloads and
shares files through its HTTP API, and your users get share links and
previews without you building file storage yourself.

This guide is for programmers embedding Open Drive. For running the
server itself see the [README](../README.md); for the full endpoint
inventory see [`API-COVERAGE.md`](../API-COVERAGE.md).

## Two integration shapes

1. **Server-to-server (the common case).** Your backend holds a scoped
   **API key** and calls Open Drive with one of the SDKs below (Node,
   Python, PHP) or the raw HTTP API. Uploads are resumable (tus), so
   large files and flaky networks are fine.
2. **Browser upload widget.** Your backend uses its API key to mint a
   **short-lived upload token** (a JWT, 5–15 minutes, bound to one
   folder) and hands that token — never the API key — to the page.
   The browser SDK ([`sdk/open-drive-sdk.js`](../sdk/README.md))
   uploads directly to Open Drive with it.

```
your backend ── API key (X-API-Key) ──────────────▶ Open Drive server
     │                                                    ▲
     └── mints upload token ──▶ browser ── token ─────────┘
                                (browser never sees the API key)
```

Rule of thumb: if code runs where your users can read it (browser,
mobile app bundle), it must never contain an API key. Mint a token
instead.

## Quickstart

### 1. Run the server

The single binary is the primary path:

```sh
cargo run --release
# Server listens on http://127.0.0.1:3000  (/healthz -> {"status":"ok"})
```

Then open <http://127.0.0.1:3000> and register the account that will
own the files. The first run creates `data/` (SQLite database, blob
store, upload staging) automatically. Build the web UI with Trunk if
you want the full interface locally — see
[Build the web UI](../README.md#build-the-web-ui) in the README;
without it the server still answers the API.

Or, optionally, one Docker Compose command
([`docker-compose.yml`](../docker-compose.yml), named volume +
healthcheck):

```sh
docker compose up --build
```

For production, put the server behind HTTPS (see
[Security notes](#security-notes)) and set `OPEN_DRIVE_SECRET_KEY`
and `OPEN_DRIVE_PUBLIC_URL` (share links are built from the public
URL). All configuration is `OPEN_DRIVE_*` environment variables —
see the table in the [README](../README.md#configuration).

### 2. Create an API key

In the web UI: **Settings → API keys**, name the key, tick the scopes
it needs, create it. The raw key is **shown exactly once** — copy it
into your backend's secret store (an environment variable such as
`OPEN_DRIVE_API_KEY` in the examples). The server stores only a
SHA-256 hash of it, so a lost key cannot be recovered; revoke it in
the same Settings card and create a new one. Revocation takes effect
immediately.

Scopes are enforced on every route. Pick the least privilege your
code needs:

| Scope | Grants |
|---|---|
| `files:read` | All reads: list/browse, get node, search, download (including `POST /nodes/download-zip`), trash/favorites/playlists/classifications/comments/activity listings, share listings, `GET /storage/usage` |
| `files:write` | Mutations: create folder, rename/move/delete, trash restore/permanent delete, multipart small upload, favorites, playlists, classifications, comments, notifications — and everything `uploads:create` grants |
| `shares:create` | Create, update and revoke share links and per-user grants |
| `uploads:create` | tus uploads and minting browser upload tokens only (the narrow, upload-only credential) |

Details worth knowing:

- The Settings form pre-checks `files:read` + `files:write`; tick
  `shares:create` / `uploads:create` only if you need them, and
  untick what you don't.
- For the examples below (upload + share link) you need
  **`files:write` + `shares:create`**. An `uploads:create`-only key
  can do the tus upload but not the share link — and not a zero-byte
  upload, which the SDKs route through the multipart endpoint (see
  [Uploads](#uploads-resumable-tus-and-the-zero-byte-exception)).
- `GET /api/v1/me` works with any authenticated key (a cheap "is my
  key valid?" check). Everything else needs its scope; a missing
  scope is `403` with error code `forbidden`.
- **API keys are forbidden on the account surface**, whatever scopes
  they carry: settings (including compression settings), password
  change, profile update, avatar, dashboard stats, user lookup,
  backup status, and API-key management itself. An API key is an
  integration credential, never an account credential — a leaked key
  cannot change the account password or mint more keys.

### 3. Upload a file and get a share link (~10 lines)

Runnable versions live in `examples/` ([Node](../examples/node/README.md),
[Python](../examples/python/README.md), [PHP](../examples/php/README.md));
these snippets are the same call shapes. All three read
`OPEN_DRIVE_URL` (your server origin, e.g.
`https://drive.example.com`) and `OPEN_DRIVE_API_KEY` from the
environment.

**Node.js / TypeScript** ([example](../examples/node/README.md),
[SDK](../sdks/node/README.md)):

```ts
import { OpenDriveClient } from '@aaboudeif/open-drive';

const drive = new OpenDriveClient({
  baseUrl: process.env.OPEN_DRIVE_URL,      // e.g. https://drive.example.com
  apiKey: process.env.OPEN_DRIVE_API_KEY,   // from Settings → API keys
});

const { fileId } = await drive.uploadFile('./report.pdf');
const share = await drive.createShareLink({ fileId }); // viewer link
console.log(share.url); // shown once — store it
```

**Python** ([example](../examples/python/README.md),
[SDK](../sdks/python/README.md)):

```python
import os
from open_drive import OpenDriveClient

client = OpenDriveClient(os.environ["OPEN_DRIVE_URL"],
                         os.environ["OPEN_DRIVE_API_KEY"])

# Resumable upload (tus, any size); returns after the server
# finished processing and the durable file id exists.
result = client.upload_file("report.pdf")

# Public viewer link (url/token are shown only at creation time).
link = client.create_share_link(file_id=result.file_id)
print(result.file_id, link.url)
```

**PHP** ([example](../examples/php/README.md),
[SDK](../sdks/php/README.md)):

```php
<?php
require __DIR__ . '/vendor/autoload.php';

use OpenDrive\OpenDriveClient;

$drive = new OpenDriveClient(
    getenv('OPEN_DRIVE_URL'),      // e.g. https://drive.example.com
    getenv('OPEN_DRIVE_API_KEY'),  // server-side only — never in a browser
);

$uploaded = $drive->uploadFile('/path/to/report.pdf');
$share = $drive->createShareLink(['file_id' => $uploaded['file_id']]);
echo $share['url'], PHP_EOL;
```

The upload returns the durable **file id** — store it in your own
database to download, share or delete the file later. The share
`url`/`token` are shown only at creation time; store them if you
need them again.

## SDKs

Three server-side SDKs, all zero-dependency, versioned independently
of the server (each starts at 0.1.0). **None of them is published to
a package registry yet** (no npm, PyPI or Packagist release) —
publishing is prepared (see [PUBLISHING.md](../PUBLISHING.md)) but
until the first release, install from a clone of this repository and
pin the commit you install from. Each SDK README has the full method
reference and install details.

| SDK | Package | Requirements | Install from the repo |
|---|---|---|---|
| [Node / TypeScript](../sdks/node/README.md) | `@aaboudeif/open-drive` | Node ≥ 18, built-in `fetch` | `npm install /path/to/open-drive/sdks/node` (the `prepare` script compiles the TypeScript on install), or `npm pack` a tarball in `sdks/node` and install that. npm cannot install from a git subdirectory, so `npm install github:…` does not work. |
| [Python](../sdks/python/README.md) | `open_drive` (distribution `open-drive-sdk`) | Python ≥ 3.10, standard library only | `pip install ./sdks/python`, or skip installing: `PYTHONPATH=sdks/python python3 your_script.py` |
| [PHP](../sdks/php/README.md) | `aboudeif/open-drive` | PHP ≥ 8.1, `ext-curl` + `ext-json`; framework-free (Laravel-friendly) | Composer [path repository](https://getcomposer.org/doc/05-repositories.md#path) pointing at `sdks/php`, or require the source files directly (see the SDK README) |

### Methods

Every SDK covers the same surface. Method names differ by language
convention; the required API-key scope is the same.

| What | Node | Python | PHP | Scope |
|---|---|---|---|---|
| Key owner's profile | `me()` | `me()` | `me()` | any key |
| Storage usage vs. quota | `storageUsage()` | `storage_usage()` | `storageUsage()` | `files:read` |
| List a folder (cursor page) | `list({ parentId, … })` | `list(parent_id=…)` | `list(?parentId, options)` | `files:read` |
| Get one file/folder | `getNode(id)` | `get_node(id)` | `getNode(id)` | `files:read` |
| Search name + content | `search(query, { … })` | `search(query)` | `search(query, options)` | `files:read` |
| Download bytes / to file | `download(id)`, `downloadToFile(id, path)` | `download(id)`, `download_to_file(id, path)` | `download(id)`, `downloadToFile(id, path)` | `files:read` |
| Create folder | `createFolder(name, parentId?)` | `create_folder(name, parent_id=None)` | `createFolder(name, ?parentId)` | `files:write` |
| Resumable upload (tus) | `uploadFile(source, { name, parentId, onProgress })` | `upload_file(path, parent_id=None, progress=None)` | `uploadFile(path, ?parentId, ?progress)` | `uploads:create` or `files:write` |
| One-shot small upload | `uploadSmall(source, { name, parentId })` | `upload_small(path, parent_id=None)` | `uploadSmall(path, ?parentId)` | `files:write` |
| Share link | `createShareLink({ fileId \| folderId, role, password, expiresAt, downloadLimit, label, hideDownload })` | `create_share_link(file_id=…, folder_id=…, role="viewer", …)` | `createShareLink(options)` | `shares:create` |
| Delete (to trash) | `deleteNode(id)` | `delete_node(id)` | `deleteNode(id)` | `files:write` |
| Mint browser upload token | `createUploadToken({ folderId, operations, lifetimeSecs })` | `create_upload_token(folder_id, …)` | `createUploadToken(folderId, …)` | `uploads:create` or `files:write` |

Return shapes follow each language's conventions (Node/PHP keep the
server's snake_case DTO fields; Python returns dataclasses with the
full DTO in `.raw`). Timestamps are epoch milliseconds. Share-link
`role` defaults to `viewer` (also `editor`, `uploader`);
`expires_at`/`expiresAt` is epoch milliseconds, absent = the
server's default expiry.

### Uploads: resumable tus and the zero-byte exception

`uploadFile` / `upload_file` / `uploadFile` speak
[tus 1.0.0](https://tus.io/protocols/resumable-upload): create the
upload, PATCH chunks, resync with HEAD after a `409` offset
mismatch, then poll until the server finishes processing
(compression, thumbnails, indexing) and the durable file id exists.
The call returns only then — the file id you get back is final.

One exception: **zero-byte files**. The server's tus implementation
finalises an upload on the chunk that reaches the declared length,
so a zero-length tus session never completes. The SDKs detect this
and route zero-byte uploads through the multipart endpoint
automatically (the returned upload id is `null` in that case). That
path is a `files:write` mutation — an `uploads:create`-only key
cannot upload an empty file.

The multipart path (`uploadSmall` / `upload_small`) is also
available directly for small files; it is capped by the server's
`OPEN_DRIVE_SMALL_UPLOAD_MAX_BYTES` (100 MiB by default) and is not
resumable, so prefer the tus call unless you know the file is small.

### Errors

API errors arrive in a stable envelope (see
[Raw HTTP API](#raw-http-api-other-languages)):

```json
{ "error": { "code": "forbidden", "message": "forbidden", "request_id": "…" } }
```

`code` is the contract — branch on it, not on `message` (a stable
key the web UI localises). `details` is present only for
`validation_failed` (422) and carries the specific detail key.
Common codes: `unauthorized` (401, bad/missing key), `forbidden`
(403, missing scope or account surface), `not_found` (404),
`conflict` / `offset_mismatch` (409), `payload_too_large` and
`storage.quota_exceeded` (413), `rate_limited` (429). Quote the
`request_id` (also the `X-Request-Id` response header) when
reporting a server problem.

Each SDK surfaces this as one exception type carrying the HTTP
status, the stable code, the request id and any details:
`OpenDriveError` (Node, Python) / `OpenDrive\OpenDriveException`
(PHP). Status `0` means no HTTP response (network failure,
client-side validation, upload timeout). The API key is never logged
and never appears in an exception.

## Browser embedding

For uploads straight from a web page, your backend mints a token and
the page uses the dependency-free browser SDK in
[`sdk/`](../sdk/README.md):

1. **Mint on your server** with the API key (scope `uploads:create`
   or `files:write`) — via an SDK or
   `POST /api/v1/tokens/upload` with
   `{"folder_id": "…", "operations": ["upload"], "lifetime_secs": 600}`.
   Only an API key can mint; a session cannot. The token is a JWT
   valid 5–15 minutes (default 10, `OPEN_DRIVE_UPLOAD_JWT_LIFETIME_SECS`),
   bound to that one folder and operation set.

   ```ts
   // On your server (API key stays here):
   const { token } = await drive.createUploadToken({ folderId });
   // Send `token` to the page; the browser SDK uploads with it:
   ```

2. **Upload in the page** with the token:

   ```html
   <script type="module">
     import { createUploader } from './open-drive-sdk.js'; // from sdk/
     const uploader = createUploader({ token, baseUrl: 'https://drive.example.com' });
     uploader.on('complete', ({ detail }) => console.log(detail.fileId));
     await uploader.upload(fileInput.files[0]);
   </script>
   ```

   Uploads are tus (resumable), one at a time per uploader;
   `uploader.abort()` cancels. Mint a fresh token per upload
   session; do not persist or reuse tokens. The full API (events,
   iframe `postMessage` model, error codes) is in
   [`sdk/README.md`](../sdk/README.md), with a runnable page in
   [`sdk/demo.html`](../sdk/demo.html).

3. **Register your page's origin on the API key.** CORS is enforced
   per key: the server reflects an `Origin` only when it is in the
   allow-list of the key that minted the token, so register every
   embedding origin (scheme + host + port, no trailing slash, e.g.
   `https://app.example.com`). An unregistered origin fails as a
   browser CORS error, not an HTTP error. Note: the Settings UI
   currently sets only name + scopes — set `origins` (and
   `root_folder_id`, below) when creating the key through the API:
   `POST /api/v1/api-keys` with
   `{"name": "…", "scopes": ["uploads:create"], "origins": ["https://app.example.com"]}`
   using a logged-in session (API keys cannot manage keys).

**Share previews** embed without any token machinery: point an
iframe at the share link's preview route —

```html
<iframe
  src="https://drive.example.com/s/<share-token>/preview"
  sandbox="allow-scripts"
  title="Shared file preview">
</iframe>
```

The preview response sets `Content-Security-Policy: frame-ancestors *`
(deliberate: the share token is an unguessable bearer token and the
preview is read-only, so framing it enables no state-changing
action), and it renders exactly what the share's role permits. Keep
`sandbox="allow-scripts"` and do not add `allow-same-origin`. See
[`sdk/README.md`](../sdk/README.md#embedding-a-share-preview-fr-e6)
for the reasoning.

## Raw HTTP API (other languages)

No SDK for your language? The API is plain HTTP + JSON under
`/api/v1`:

- **Auth:** `X-API-Key: <key>` header (never in the URL). Browser
  upload tokens use `Authorization: Bearer <jwt>` on the tus routes
  only.
- **Envelope:** success is `{ "data": …, "meta": { "request_id": … } }`;
  paginated lists put the items in `data` and `next_page_token` in
  `meta`. Errors are `{ "error": { "code", "message", "details"?,
  "request_id" } }`. Non-JSON bodies (downloads, ZIPs, tus) pass
  through unwrapped. Every response carries `X-Request-Id`.
- **Pagination:** cursor-based everywhere — `page_size` (default
  100, max 1000) and the opaque `page_token` from the previous
  response's `next_page_token`. No offset/limit.
- **Browse/read** (`files:read`): `GET /nodes?parent_id=…` (root when
  omitted), `GET /nodes/{id}`, `GET /nodes/{id}/path`,
  `GET /search?q=…`, `GET /files/{id}/download` (attachment; a
  folder id returns a ZIP of its subtree; `/files/{id}/content` is
  the inline variant), `POST /nodes/download-zip`
  with `{"ids": […]}`, `GET /storage/usage`, `GET /me` (any key).
- **Mutate** (`files:write`): `POST /folders` with
  `{"kind": "folder", "name": "…", "parent_id": …}`,
  `PATCH /nodes/{id}` (rename/move, `base_version` required),
  `DELETE /nodes/{id}` (to trash).
- **Upload, small:** `POST /files` as `multipart/form-data` with a
  `file` field (filename required) and optional `parent_id` field;
  `201` with the file node. Capped by
  `OPEN_DRIVE_SMALL_UPLOAD_MAX_BYTES` (100 MiB default).
- **Upload, resumable:** tus 1.0.0 — `POST /uploads` with
  `Tus-Resumable: 1.0.0`, `Upload-Length` and `Upload-Metadata`
  (`filename` base64, optional `parent_id` base64), then
  `PATCH /uploads/{id}` chunks with `Upload-Offset`,
  `HEAD /uploads/{id}` to resume, `DELETE /uploads/{id}` to cancel,
  and poll `GET /uploads/{id}` until `completed` (with `file_id`) or
  `failed`/`expired`.
- **Share** (`shares:create`): `POST /shares` with exactly one of
  `file_id` / `folder_id`, plus optional `role`
  (`viewer` default), `password`, `expires_at` (epoch ms),
  `download_limit`, `label`, `hide_download`. The response `url` and
  `token` are shown once. `PATCH`/`DELETE /shares/{id}` update/revoke
  links and user grants; `POST /nodes/{id}/shares` creates a
  per-user grant.
- **Mint a browser token:** `POST /tokens/upload` (API key only) as
  described under [Browser embedding](#browser-embedding).

That is the integration surface; the API also covers comments,
activity, favorites, playlists, classifications, notifications,
trash, versions and jobs under the same scope rules. The full
inventory, with history and caveats, is
[`API-COVERAGE.md`](../API-COVERAGE.md) — note its early tables use
the removed `/v1` prefix; the live API is `/api/v1` only.

## Security notes

- **Keep the key server-side.** Environment variable or secret
  store, never in browser code, a mobile bundle, a URL, or a log. If
  a key leaks, revoke it in Settings → API keys and issue a new one;
  revocation is immediate.
- **Least privilege.** One key per integration, with only the scopes
  it uses: a read-only reporting job gets `files:read`; an
  upload-only browser-token minter gets `uploads:create`. Remember
  the account surface is closed to keys entirely, so even a
  full-scope key cannot change the password or create more keys.
- **Root-folder confinement is partial (known limitation).** A key
  can carry a `root_folder_id` (set via `POST /api/v1/api-keys`, not
  yet in the Settings UI), but today it confines only **minted
  upload tokens** — a token can be minted only for that folder or a
  descendant. Direct API-key calls (list, download, delete, …) are
  **not** yet confined to the root folder; they reach the whole
  drive of the key's owner within their scopes. Do not rely on
  `root_folder_id` to isolate a direct-API integration — use a
  dedicated user account for that.
- **HTTPS in production.** Terminate TLS at a reverse proxy;
  [`Caddyfile.example`](../Caddyfile.example) is a ready Caddy setup
  with automatic HTTPS. Set `OPEN_DRIVE_PUBLIC_URL` to the public
  `https://` origin so share links and cookies are correct.
- **Set `OPEN_DRIVE_SECRET_KEY`** to a long random value in
  production. Without it the server generates an ephemeral secret on
  every start, so sessions and minted tokens do not survive a
  restart (the Compose file reads it from your `.env`).
- **Share links are bearer tokens.** Anyone holding the URL can use
  it within its role. Use `password`, `expires_at` and
  `download_limit` for anything sensitive, and store the token like
  a credential.

## Where to go next

- Runnable examples: [Node](../examples/node/README.md) ·
  [Python](../examples/python/README.md) ·
  [PHP](../examples/php/README.md)
- SDK references: [Node](../sdks/node/README.md) ·
  [Python](../sdks/python/README.md) · [PHP](../sdks/php/README.md) ·
  [browser](../sdk/README.md)
- Full endpoint inventory: [`API-COVERAGE.md`](../API-COVERAGE.md)
- Running the server: [README](../README.md)
