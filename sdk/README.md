# Open Drive JS SDK

Thin, framework-free JavaScript SDK for embedding Open Drive uploads in
a third-party page (`sdk/open-drive-sdk.js`). No dependencies, no build
step: load it as an ES module and call `OpenDrive.createUploader`.

## Quick start (third-party page)

```html
<script type="module">
  import { createUploader } from './open-drive-sdk.js';

  // The token comes from YOUR server, which minted it with its API key.
  // The browser never sees the API key (see "Token flow" below).
  const uploader = createUploader({
    token: window.OPEN_DRIVE_UPLOAD_TOKEN, // short-lived JWT, 5–15 min
    baseUrl: 'https://drive.example.com',
  });

  uploader.on('progress', ({ detail }) => {
    console.log(`${detail.loaded} / ${detail.total} bytes`);
  });
  uploader.on('complete', ({ detail }) => {
    console.log('uploaded file id:', detail.fileId);
  });
  uploader.on('error', ({ detail }) => {
    console.error('upload failed:', detail.code);
  });

  document.querySelector('#file').addEventListener('change', (event) => {
    uploader.upload(event.target.files[0]);
  });
</script>
<input type="file" id="file">
```

Or use the global (the module also sets `window.OpenDrive`):

```html
<script type="module">
  import './open-drive-sdk.js';
  const { createUploader } = window.OpenDrive;
</script>
```

One uploader handles one upload at a time; `uploader.abort()` cancels
the in-flight upload. `upload(file)` returns a promise that resolves
with `{ fileId, uploadId, name, size }` — the same object the
`complete` event carries. `fileId` is the durable file id, available
only after the server finishes processing the upload (FR-E2).

## Token flow (read this before embedding)

1. **Server side (your backend):** call `POST /api/v1/tokens/upload`
   with your scoped API key in the `X-API-Key` header. The response is
   a JWT valid for 5–15 minutes (default 10), scoped to one folder and
   one operation set (`operations`, e.g. `["upload"]`).
2. **Hand the JWT to the browser** (e.g. render it into the page or
   return it from your own endpoint). The JWT is short-lived and
   single-purpose, so exposing it to the browser is the designed flow.
3. **The SDK uses only that JWT** (`Authorization: Bearer <jwt>`).
   A full API key must NEVER appear in browser JavaScript, in a URL,
   or in a log (FR-E4, NFR-S6). If you see an API key in your page
   source, the integration is wrong.

## How uploads work

The SDK uploads with **tus 1.0.0 only**, so every upload is resumable
by construction: `POST /api/v1/uploads` (creation) → `PATCH` chunks of
1 MiB → `HEAD` to resume after a `409` offset mismatch → poll
`GET /api/v1/uploads/{id}` until the status is `completed` (with
`file_id`) or `failed`/`expired`. If the server sends an
`X-OpenDrive-File-Id` header on the final `PATCH`, the SDK completes
immediately without polling. JSON responses arrive in the
`{data, meta}` envelope (Phase 1 item 1.1); the SDK unwraps `data`
for the status poll.

> Contract note (gap G-1 in `API-COVERAGE.md`): the status endpoint
> `GET /api/v1/uploads/{id}` is not in the doc 03 §5 sketch and belongs to
> Stream 3 (tus). The SDK polls it; until Stream 3 lands it, the
> `complete` event cannot fire with a file id.

## CORS model (FR-E7)

CORS is enforced per API key on the server, not in the SDK:

- The server reflects an `Origin` only when it is in the allow-list of
  the credential the request carries — the origins registered on the
  API key that minted the token (`api_keys.origins`).
- A page on any other origin gets **no CORS headers** and the browser
  blocks the response. That is the enforcement: the SDK does not (and
  cannot) bypass it.
- Preflight (`OPTIONS`) requests carry no credentials, so the server
  answers them from the union of all non-revoked keys' origins. The
  actual request that follows is still checked exactly, per
  credential — the preflight grants no data access.
- Register the origins of every page that embeds the uploader on the
  API key (including scheme and port). An unregistered origin fails
  with a CORS error in the browser console, not with an HTTP error
  from the SDK.

## postMessage model (FR-E7)

When the uploader is embedded via an `<iframe>`, pass the iframe as
`target`:

```js
const uploader = createUploader({
  token,
  baseUrl: 'https://drive.example.com',
  target: document.querySelector('#od-frame'), // <iframe>
});
```

- The SDK accepts a `complete` message from the frame **only when
  both checks pass**: `event.origin` is in `allowedOrigins` (default:
  the SDK's own base origin) **and** `event.source` is that iframe's
  `contentWindow`. A message failing either check is ignored silently —
  a forged completion can never invent a file id.
- When the SDK itself runs inside an iframe, it notifies its parent
  with `postMessage(..., <explicit origin>)` — never `'*'`.
- Without an iframe target and outside an iframe, the SDK ignores
  incoming messages entirely (there is no legitimate counterpart).

## Embedding a share preview (FR-E6)

```html
<iframe
  src="https://drive.example.com/s/<share-token>/preview"
  sandbox="allow-scripts"
  title="Shared file preview">
</iframe>
```

- The preview renders exactly what the share link's role permits
  (read-only stays read-only, FR-S4).
- Use `sandbox="allow-scripts"` and **do not** add
  `allow-same-origin`: the framed preview then runs in an opaque
  origin and cannot reach the parent page's DOM, while postMessage
  still works.
- The preview response sets `Content-Security-Policy: frame-ancestors
  *`. That is deliberate, not an oversight: the share token is an
  unguessable bearer token, so any site holding it can already fetch
  the content directly, and the preview is read-only, so framing it
  enables no state-changing action (no clickjacking target). The
  first-party app itself is protected by `frame-ancestors 'self'`.
  A per-share frame-origin list is a v0.2 hardening item (shares have
  no origins column in the MVP schema).

## API reference

### `createUploader(options)`

| Option | Type | Notes |
|---|---|---|
| `token` | string, required | Short-lived upload JWT. Never an API key. |
| `target` | element or selector, optional | Drop target, or an `<iframe>` for the postMessage embed flow. |
| `baseUrl` | string, optional | Server origin. Defaults to the page's own origin. |
| `allowedOrigins` | string[], optional | Origins accepted for postMessage. Default: the base origin. |
| `chunkSize` | number, optional | Bytes per tus chunk. Default 1 MiB. |
| `onComplete` / `onError` / `onProgress` | function, optional | Callbacks; the same payloads are also emitted as events. |

### Uploader

| Member | Notes |
|---|---|
| `upload(file)` | `Promise<{ fileId, uploadId, name, size }>`. Emits `progress` per chunk, `complete` on success. |
| `abort()` | Cancels the in-flight upload. |
| `on(type, listener)` | `complete` / `progress` / `error`. Returns the uploader (chainable). Also a standard `EventTarget`. |
| `OpenDrive.version` | SDK version string. |

### Errors

Failures reject `upload()` with an `OpenDriveError` carrying a stable
`.code` (`token_required`, `base_url_required`, `upload_too_large`
(413), `upload_timeout`, `upload_failed`) and fire an `error` event
with the same object. No error message ever contains a token.

## Demo page

`sdk/demo.html` is a minimal third-party page using the SDK (file
picker + token field + log). It is the page the Playwright SDK test
(`tests/e2e/sdk.spec.ts`) drives. Serve it from any static host with
`open-drive-sdk.js` next to it — it needs no server-side code of its
own, only an Open Drive server to upload to. The page contains a
clearly-marked test-only hook (`window.__openDriveTest`) used by the
E2E test to dispatch forged postMessage events; it is not part of the
SDK's public API.

## Security notes

- Never put a full API key in browser code, a URL, or a log.
- The minted JWT is short-lived (5–15 min). Mint a fresh one per
  upload session; do not reuse or persist tokens.
- The SDK stores nothing: no `localStorage`, no cookies, no token in
  any URL. The token lives in one closure and dies with the uploader.
- `complete` events carry file ids, never file contents.
