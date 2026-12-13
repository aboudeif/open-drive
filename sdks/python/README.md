# Open Drive Python SDK

Server-to-server client for [Open Drive](../../README.md): upload,
list, download, search and share files from your own backend with an
API key. **Standard library only** (urllib) — zero dependencies, so
it works anywhere Python 3.10+ runs. Typed (dataclasses + `py.typed`).

> **Not on PyPI yet.** Install from this repository (below). The
> distribution is named `open-drive-sdk` (import name `open_drive`) and
> PyPI publishing is prepared, but nothing has been published yet, so
> `pip install open-drive-sdk` does not work yet. This SDK is versioned
> independently of the Open Drive server; the current SDK version is
> 0.1.0.

## Install (from a clone of this repo)

```bash
pip install ./sdks/python
```

Offline / no build isolation (uses your local setuptools):

```bash
pip install --no-build-isolation ./sdks/python
```

Or skip installing entirely — the package uses a flat layout, so
pointing `PYTHONPATH` at this folder is enough:

```bash
PYTHONPATH=sdks/python python3 your_script.py
```

## Quickstart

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

A runnable version of this lives in
[`examples/python/`](../../examples/python/README.md).

## API surface

| Method | What it does | Scope required |
|---|---|---|
| `me()` | API key owner's profile | any authenticated key |
| `storage_usage()` | Used bytes vs. quota cap | `files:read` |
| `list(parent_id=None, category=None, sort=None, order=None, page_size=None, page_token=None)` | One page of a folder's children (root if omitted); alias `list_nodes` | `files:read` |
| `get_node(id)` | One file/folder | `files:read` |
| `search(query, page_size=None, page_token=None)` | Filename + content search | `files:read` |
| `download(id)` / `download_to_file(id, path)` | File bytes / streamed to disk | `files:read` |
| `create_folder(name, parent_id=None)` | New folder | `files:write` |
| `upload_small(path, parent_id=None)` | One-shot multipart upload (server size cap) | `files:write` |
| `upload_file(path, parent_id=None, progress=None)` | Resumable tus upload, any size | `uploads:create` or `files:write` |
| `delete_node(id)` | Move to trash | `files:write` |
| `create_share_link(file_id=None, folder_id=None, role="viewer", password=None, expires_at=None, download_limit=None, label=None, hide_download=False)` | Share link (`expires_at` = epoch ms) | `shares:create` |
| `create_upload_token(folder_id, operations=None, lifetime_secs=None)` | Mint a browser upload JWT | `uploads:create` or `files:write` |

Results are dataclasses (`Node`, `NodePage`, `ShareLink`,
`UploadResult`, `User`, `StorageUsage`, `SearchPage`, `UploadToken`)
that tolerate unknown fields from newer servers — the full original
DTO is always available as `.raw`. Timestamps are epoch milliseconds
except `UploadToken.expires_at` (epoch seconds).

Failures raise `OpenDriveError` with `.status`, `.code`, `.message`
and `.request_id` (quote the request id when reporting a server
problem). The API key is sent as `X-API-Key` and is never logged or
included in errors or `repr(client)`.

## Notes

- `base_url` is the server origin (`https://drive.example.com`); a
  trailing `/api/v1` is tolerated. The tus `Location` header is built
  from the server's configured public URL, so the SDK takes only the
  upload id from it and keeps talking to your `base_url`.
- `upload_file` mirrors the browser SDK's tus handling: creation
  with base64 `Upload-Metadata` (`filename`, `parent_id`), 1 MiB
  PATCH chunks, HEAD resync on a 409 offset mismatch, then polling
  `GET /uploads/{id}` until `completed`/`failed`. Chunk size and
  poll timing are keyword arguments with named-constant defaults
  (`open_drive/constants.py`). One exception: a **zero-byte** file
  goes through the multipart endpoint instead, because the server's
  tus implementation never finalises a zero-length session; the
  result's `upload_id` is `None` in that case (and that path needs
  `files:write`).
- **Browser embedding:** never put an API key in a browser. Mint a
  short-lived token server-side with `create_upload_token(...)` and
  hand it to the browser SDK at
  [`../../sdk/open-drive-sdk.js`](../../sdk/open-drive-sdk.js).

## Tests

Stub-server tests (no real server needed), from the repository root:

```bash
PYTHONPATH=sdks/python python3 -m unittest discover -s sdks/python/tests -v
```

or from this folder: `python3 -m unittest discover -v`.
