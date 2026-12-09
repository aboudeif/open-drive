/**
 * Open Drive JS SDK (FR-E5–E7) — thin, framework-free, no dependencies,
 * no build step.
 *
 * This file is an ES module that ALSO assigns the `OpenDrive` global, so
 * it works both ways:
 *
 *   <script type="module">
 *     import { createUploader } from './open-drive-sdk.js';
 *   </script>
 *
 *   <script type="module">
 *     import './open-drive-sdk.js';
 *     const { createUploader } = window.OpenDrive;
 *   </script>
 *
 * The SDK wraps the REST + tus 1.0.0 upload endpoints. It takes ONLY the
 * short-lived JWT minted by `POST /api/v1/tokens/upload` (FR-E4) — never a
 * full API key. The token lives in a closure for the lifetime of one
 * uploader; it is never written to storage, never put in a URL, and
 * never logged.
 *
 * Upload path (tus-only, so every upload is resumable by construction):
 *   1. `POST /api/v1/uploads` (creation) → `201` + `Location` header.
 *   2. `PATCH` chunks (`Content-Type: application/offset+octet-stream`)
 *      until `Upload-Offset` equals the file size. A `409` offset
 *      mismatch triggers one `HEAD` to learn the server offset, then the
 *      upload resumes from there.
 *   3. The server processes the upload asynchronously (FR-E2), so the
 *      SDK polls `GET /api/v1/uploads/{id}` until the status is `completed`
 *      (with `file_id`) or `failed`/`expired` — or, if the server sends
 *      an `X-OpenDrive-File-Id` header on the final `PATCH`, the SDK
 *      completes immediately without polling. The status endpoint is a
 *      Stream 3 contract (see API-COVERAGE.md, gap G-1).
 *   4. A `complete` event fires with `{ fileId, uploadId, name, size }`,
 *      and the `upload()` promise resolves with the same object.
 *
 * CORS (FR-E7): the server reflects an `Origin` only when it is in the
 * allow-list of the credential the request carries (the API key that
 * minted the token). A page on any other origin gets no CORS headers
 * and the browser blocks the response. Preflights are answered from the
 * union of all keys' origins (browsers send no credentials on a
 * preflight); the actual request is still checked exactly.
 *
 * postMessage (FR-E7): when the uploader is embedded via an `<iframe>`
 * (pass the iframe as `target`), the SDK only accepts `complete`
 * messages whose `event.origin` is in `allowedOrigins` (default: the
 * SDK's own base origin) AND whose `event.source` is that iframe's
 * `contentWindow`. Messages failing either check are ignored. When the
 * SDK itself runs inside an iframe, it notifies its parent with an
 * explicit `targetOrigin` — never `'*'`.
 *
 * All numbers in this file are named constants at the top (doc 02
 * NFR-C1 applies to the SDK too). No secret, token or API key is ever
 * logged or included in an error message.
 */

/** SDK version (matches the server's 0.2.0). */
const SDK_VERSION = '0.2.0';

/** tus protocol version sent on every tus request. */
const TUS_VERSION = '1.0.0';

/** Bytes per tus PATCH chunk (1 MiB). */
const TUS_CHUNK_SIZE_BYTES = 1024 * 1024;

/** Milliseconds between upload-status polls. */
const POLL_INTERVAL_MS = 1000;

/** Milliseconds before polling for upload completion gives up (5 min). */
const POLL_TIMEOUT_MS = 5 * 60 * 1000;

/** Response header carrying the file id on the final PATCH, when the
 * server knows it already (Stream 3 may send it; polling is the
 * fallback). Header names are case-insensitive on the wire. */
const FILE_ID_HEADER = 'x-opendrive-file-id';

/** postMessage type the SDK accepts as an upload-completion notice from
 * an embedded frame, and sends to a parent frame. */
const MESSAGE_COMPLETE = 'open-drive:complete';

/**
 * Base64-encode a UTF-8 string (tus `Upload-Metadata` values are
 * base64). `btoa` alone would corrupt non-Latin-1 characters.
 *
 * @param {string} text
 * @returns {string}
 */
function base64EncodeUtf8(text) {
  const bytes = new TextEncoder().encode(text);
  let binary = '';
  for (const byte of bytes) {
    binary += String.fromCharCode(byte);
  }
  return btoa(binary);
}

/**
 * Extract the upload id from a tus creation `Location` header, which
 * may be an absolute URL or a bare path (`/api/v1/uploads/<id>`).
 *
 * @param {string} location
 * @param {string} baseUrl
 * @returns {string}
 */
function uploadIdFromLocation(location, baseUrl) {
  const url = new URL(location, baseUrl);
  const segments = url.pathname.split('/').filter((part) => part !== '');
  return segments[segments.length - 1] || '';
}

/**
 * An error carrying a stable machine-readable `code` (never a token,
 * never a secret). The `upload()` promise rejects with one of these;
 * an `error` event fires with the same object.
 */
class OpenDriveError extends Error {
  /**
   * @param {string} code Stable code, e.g. `upload_failed`.
   * @param {string} message Human-readable detail (no secrets).
   */
  constructor(code, message) {
    super(message);
    this.name = 'OpenDriveError';
    this.code = code;
  }
}

/**
 * @typedef {object} UploaderOptions
 * @property {string} token Short-lived upload JWT from
 *   `POST /api/v1/tokens/upload`. Required. Never an API key.
 * @property {HTMLElement|string} [target] Drop target element (or
 *   selector) for drag-and-drop, or an `<iframe>` whose hosted uploader
 *   frame the SDK should accept postMessage completion notices from.
 * @property {string} [baseUrl] Open Drive server origin. Defaults to
 *   the page's own origin (same-origin embed).
 * @property {string[]} [allowedOrigins] Origins accepted for postMessage
 *   (default: the SDK's own base origin). Other origins are ignored.
 * @property {number} [chunkSize] Bytes per tus PATCH chunk
 *   (default `TUS_CHUNK_SIZE_BYTES`).
 * @property {(detail: object) => void} [onComplete] Called with the
 *   `complete` event detail.
 * @property {(error: OpenDriveError) => void} [onError] Called when the
 *   upload fails.
 * @property {(detail: object) => void} [onProgress] Called with
 *   `{ loaded, total }` after each chunk.
 */

/**
 * @typedef {object} UploadResult
 * @property {string} fileId The durable file id (only exists after
 *   processing succeeds, FR-E2).
 * @property {string} uploadId The tus upload-session id.
 * @property {string} name The uploaded file name.
 * @property {number} size The uploaded file size in bytes.
 */

class OpenDriveUploader extends EventTarget {
  /**
   * @param {UploaderOptions} options
   */
  constructor(options) {
    super();
    if (!options || typeof options.token !== 'string' || options.token === '') {
      throw new OpenDriveError('token_required', 'createUploader requires a token');
    }
    /** @private The minted JWT; closure-only, never stored or logged. */
    this._token = options.token;
    /** @private Server origin, no trailing slash. */
    this._baseUrl = String(options.baseUrl || '').replace(/\/$/, '')
      || (typeof window !== 'undefined' ? window.location.origin : '');
    if (this._baseUrl === '') {
      throw new OpenDriveError('base_url_required', 'createUploader requires a baseUrl');
    }
    /** @private Origins accepted for postMessage. */
    this._allowedOrigins = options.allowedOrigins || [new URL(this._baseUrl).origin];
    /** @private Bytes per tus chunk. */
    this._chunkSize = options.chunkSize || TUS_CHUNK_SIZE_BYTES;
    /** @private Optional callbacks (events fire regardless). */
    this._onComplete = options.onComplete || null;
    this._onError = options.onError || null;
    this._onProgress = options.onProgress || null;
    /** @private Abort controller for the in-flight upload, if any. */
    this._abort = null;
    /** @private The iframe whose messages are trusted, if any. */
    this._frame = null;
    /** @private The window that must have sent a postMessage, if known. */
    this._expectedSource = null;

    const target = resolveTarget(options.target);
    if (target && target.tagName === 'IFRAME') {
      this._frame = target;
      this._expectedSource = target.contentWindow;
    }
    if (typeof window !== 'undefined') {
      window.addEventListener('message', (event) => this._onMessage(event));
    }
  }

  /**
   * Register a listener (`complete`, `progress`, `error`). Returns the
   * uploader, so calls chain.
   *
   * @param {string} type
   * @param {EventListener} listener
   * @returns {OpenDriveUploader}
   */
  on(type, listener) {
    this.addEventListener(type, listener);
    return this;
  }

  /**
   * Upload one file via tus and resolve with its file id.
   * Emits `progress` after each chunk and `complete` on success.
   *
   * @param {File|Blob} file The file to upload. A `Blob` without a
   *   `name` is uploaded as `upload.bin`.
   * @returns {Promise<UploadResult>}
   */
  async upload(file) {
    const name = file.name || 'upload.bin';
    const total = file.size;
    try {
      const { uploadId, uploadUrl } = await this._createUpload(file, name);
      let offset = 0;
      while (offset < total) {
        const end = Math.min(offset + this._chunkSize, total);
        const chunk = file.slice(offset, end);
        const next = await this._patchChunk(uploadUrl, chunk, offset);
        offset = next;
        this._emitProgress(offset, total);
      }
      const fileId = await this._waitForFileId(uploadId, uploadUrl);
      /** @type {UploadResult} */
      const result = { fileId, uploadId, name, size: total };
      this._emitComplete(result);
      return result;
    } catch (error) {
      const failure = error instanceof OpenDriveError
        ? error
        : new OpenDriveError('upload_failed', 'upload failed');
      this._emitError(failure);
      throw failure;
    }
  }

  /** Cancel the in-flight upload, if any. */
  abort() {
    if (this._abort) {
      this._abort.abort();
    }
  }

  /** @private Create the tus upload session; returns its id and URL. */
  async _createUpload(file, name) {
    this._abort = new AbortController();
    const response = await fetch(`${this._baseUrl}/api/v1/uploads`, {
      method: 'POST',
      headers: {
        Authorization: `Bearer ${this._token}`,
        'Tus-Resumable': TUS_VERSION,
        'Upload-Length': String(file.size),
        'Upload-Metadata': `filename ${base64EncodeUtf8(name)}`,
      },
      signal: this._abort.signal,
    });
    if (response.status === 413) {
      throw new OpenDriveError('upload_too_large', 'upload exceeds the server size limit');
    }
    if (!response.ok) {
      throw new OpenDriveError('upload_failed', `upload creation failed (${response.status})`);
    }
    const location = response.headers.get('Location') || '';
    const uploadId = uploadIdFromLocation(location, this._baseUrl);
    if (uploadId === '') {
      throw new OpenDriveError('upload_failed', 'upload creation returned no location');
    }
    return { uploadId, uploadUrl: new URL(location, this._baseUrl).toString() };
  }

  /**
   * @private Send one chunk. On a 409 offset mismatch, ask the server
   * for its offset with HEAD and report it so the caller resumes there.
   * @returns {Promise<number>} The server's offset after this chunk.
   */
  async _patchChunk(uploadUrl, chunk, offset) {
    const body = await chunk.arrayBuffer();
    const response = await fetch(uploadUrl, {
      method: 'PATCH',
      headers: {
        Authorization: `Bearer ${this._token}`,
        'Tus-Resumable': TUS_VERSION,
        'Content-Type': 'application/offset+octet-stream',
        'Upload-Offset': String(offset),
      },
      body,
      signal: this._abort.signal,
    });
    if (response.status === 409) {
      return this._serverOffset(uploadUrl);
    }
    if (!response.ok && response.status !== 204) {
      throw new OpenDriveError('upload_failed', `upload chunk failed (${response.status})`);
    }
    const next = Number(response.headers.get('Upload-Offset'));
    if (!Number.isFinite(next) || next <= offset) {
      throw new OpenDriveError('upload_failed', 'upload stalled: server offset did not advance');
    }
    // The server may already know the file id on the final chunk.
    const fileId = response.headers.get(FILE_ID_HEADER);
    if (fileId) {
      this._knownFileId = fileId;
    }
    return next;
  }

  /** @private The server's offset for an upload session (HEAD). */
  async _serverOffset(uploadUrl) {
    const response = await fetch(uploadUrl, {
      method: 'HEAD',
      headers: {
        Authorization: `Bearer ${this._token}`,
        'Tus-Resumable': TUS_VERSION,
      },
      signal: this._abort.signal,
    });
    if (!response.ok) {
      throw new OpenDriveError('upload_failed', `upload resume failed (${response.status})`);
    }
    return Number(response.headers.get('Upload-Offset') || '0');
  }

  /**
   * @private Wait until the server finishes processing the upload and
   * returns the durable file id (FR-E2: the file exists only after
   * processing succeeds). Returns immediately when the final PATCH
   * already carried the file id.
   */
  async _waitForFileId(uploadId, uploadUrl) {
    if (this._knownFileId) {
      const fileId = this._knownFileId;
      this._knownFileId = null;
      return fileId;
    }
    const started = Date.now();
    for (;;) {
      if (Date.now() - started > POLL_TIMEOUT_MS) {
        throw new OpenDriveError('upload_timeout', 'upload processing timed out');
      }
      const response = await fetch(`${this._baseUrl}/api/v1/uploads/${uploadId}`, {
        headers: { Authorization: `Bearer ${this._token}` },
        signal: this._abort.signal,
      });
      if (response.status === 404) {
        throw new OpenDriveError('upload_failed', 'upload session not found');
      }
      if (!response.ok) {
        throw new OpenDriveError('upload_failed', `upload status failed (${response.status})`);
      }
      // The status body arrives in the `{data, meta}` envelope
      // (Phase 1 item 1.1); unwrap it, tolerating a bare body.
      const body = await response.json();
      const status = body.data ?? body;
      if (status.status === 'completed' && status.file_id) {
        return status.file_id;
      }
      if (status.status === 'failed' || status.status === 'expired') {
        throw new OpenDriveError('upload_failed', `upload ${status.status}`);
      }
      await new Promise((resolve) => setTimeout(resolve, POLL_INTERVAL_MS));
    }
  }

  /** @private Emit a progress event (+ the onProgress callback). */
  _emitProgress(loaded, total) {
    const detail = { loaded, total };
    this.dispatchEvent(new CustomEvent('progress', { detail }));
    if (this._onProgress) {
      this._onProgress(detail);
    }
  }

  /** @private Emit the complete event (+ the onComplete callback). */
  _emitComplete(result) {
    this.dispatchEvent(new CustomEvent('complete', { detail: result }));
    if (this._onComplete) {
      this._onComplete(result);
    }
    // When the SDK itself runs inside an iframe, notify the parent —
    // with an explicit target origin, never '*'.
    if (typeof window !== 'undefined' && window.parent !== window) {
      window.parent.postMessage(
        { type: MESSAGE_COMPLETE, fileId: result.fileId, uploadId: result.uploadId },
        this._allowedOrigins[0],
      );
    }
  }

  /** @private Emit the error event (+ the onError callback). */
  _emitError(error) {
    this.dispatchEvent(new CustomEvent('error', { detail: error }));
    if (this._onError) {
      this._onError(error);
    }
  }

  /**
   * @private postMessage handler (FR-E7). A message is accepted only
   * when BOTH checks pass: `event.origin` is in `allowedOrigins`, and
   * `event.source` is the expected counterpart (the iframe's
   * `contentWindow` when an iframe target was given, or the parent
   * window when the SDK runs inside an iframe). Anything else is
   * ignored silently — a forged completion must never create a file id
   * out of thin air.
   */
  _onMessage(event) {
    if (!this._allowedOrigins.includes(event.origin)) {
      return;
    }
    if (!this._expectedSource) {
      // No counterpart was established (no iframe target and not
      // running inside an iframe): there is nothing legitimate to hear
      // from, so ignore the message rather than trusting origin alone.
      if (typeof window === 'undefined' || window.parent === window) {
        return;
      }
      this._expectedSource = window.parent;
    }
    if (event.source !== this._expectedSource) {
      return;
    }
    const data = event.data;
    if (!data || data.type !== MESSAGE_COMPLETE || typeof data.fileId !== 'string') {
      return;
    }
    this._emitComplete({
      fileId: data.fileId,
      uploadId: typeof data.uploadId === 'string' ? data.uploadId : '',
      name: typeof data.name === 'string' ? data.name : '',
      size: typeof data.size === 'number' ? data.size : 0,
    });
  }
}

/**
 * Resolve a `target` option (element or CSS selector) to an element, or
 * `null` when none was given.
 *
 * @param {HTMLElement|string} [target]
 * @returns {HTMLElement|null}
 */
function resolveTarget(target) {
  if (!target) {
    return null;
  }
  if (typeof target === 'string') {
    return typeof document !== 'undefined' ? document.querySelector(target) : null;
  }
  return target;
}

/**
 * Create an uploader bound to one short-lived upload JWT.
 *
 * @param {UploaderOptions} options
 * @returns {OpenDriveUploader} An `EventTarget` emitting `progress`,
 *   `complete` and `error` events, with an `upload(file)` method.
 */
function createUploader(options) {
  return new OpenDriveUploader(options);
}

const OpenDrive = {
  createUploader,
  version: SDK_VERSION,
};

if (typeof globalThis !== 'undefined') {
  globalThis.OpenDrive = OpenDrive;
}

export { createUploader, OpenDrive, OpenDriveError };
export default OpenDrive;
