import { expect, test } from '@playwright/test';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { csrfHeaders } from './helpers/api';

// SDK end-to-end tests (doc 04 §3.10, AC26).
//
// The demo page (`sdk/demo.html`) and the SDK file (`sdk/open-drive-sdk.js`)
// are served to the browser by intercepting their requests: the Open Drive
// server under test does not serve `sdk/` itself. The page runs on the
// server's origin, so `baseUrl` defaults to that origin.
//
// What runs NOW (no other stream needed):
// - the SDK loads and refuses to build an uploader without a token;
// - a forged postMessage (wrong origin, wrong source) is ignored, while a
//   message from the trusted frame (right origin AND right source) is
//   accepted;
// - a CORS request from a non-allow-listed origin gets no
//   `Access-Control-Allow-Origin` header (with no keys in the database
//   the union of allow-lists is empty, so nothing is reflected).
// - the live mint → upload → `complete` flow (the test below), which
//   needs register / API-key / mint, the tus path, and the
//   `GET /api/v1/uploads/{id}` status endpoint — all landed at assembly.

const repoRoot = join(dirname(fileURLToPath(import.meta.url)), '..', '..');
const demoHtml = readFileSync(join(repoRoot, 'sdk', 'demo.html'), 'utf-8');
const sdkJs = readFileSync(join(repoRoot, 'sdk', 'open-drive-sdk.js'), 'utf-8');

// Types for the demo page's globals (the SDK global + the test-only
// hook `window.__openDriveTest` defined in sdk/demo.html).
declare global {
  interface Window {
    OpenDrive: { version: string };
    __openDriveTest: {
      lastComplete: { fileId: string; uploadId: string } | null;
      buildUploader: () => unknown;
      dispatchLegitMessage: () => void;
      dispatchForgedMessage: () => void;
    };
  }
}

async function gotoDemo(page: import('@playwright/test').Page) {
  await page.route('**/sdk-demo', (route) =>
    route.fulfill({ status: 200, contentType: 'text/html', body: demoHtml }),
  );
  await page.route('**/open-drive-sdk.js', (route) =>
    route.fulfill({ status: 200, contentType: 'text/javascript', body: sdkJs }),
  );
  await page.goto('/sdk-demo');
  await expect(page.locator('#upload')).toBeVisible();
}

test('sdk loads and refuses to build an uploader without a token', async ({ page }) => {
  await gotoDemo(page);
  const globalExists = await page.evaluate(() => typeof window.OpenDrive !== 'undefined');
  expect(globalExists).toBe(true);
  expect(await page.evaluate(() => window.OpenDrive.version)).toBe('0.2.0');
  const code = await page.evaluate(() => {
    try {
      window.__openDriveTest.buildUploader();
      return 'no-error';
    } catch (error) {
      return (error as { code?: string }).code || 'unknown';
    }
  });
  expect(code).toBe('token_required');
});

test('forged postMessage is ignored, trusted frame message is accepted', async ({ page }) => {
  await gotoDemo(page);
  await page.fill('#token', 'test-only-token');
  await page.evaluate(() => window.__openDriveTest.buildUploader());

  await page.evaluate(() => window.__openDriveTest.dispatchForgedMessage());
  await page.waitForTimeout(200);
  expect(await page.evaluate(() => window.__openDriveTest.lastComplete)).toBeNull();

  await page.evaluate(() => window.__openDriveTest.dispatchLegitMessage());
  await page.waitForTimeout(200);
  const accepted = await page.evaluate(() => window.__openDriveTest.lastComplete);
  expect(accepted).not.toBeNull();
  expect(accepted.fileId).toBe('file-legit');
  expect(accepted.uploadId).toBe('upload-legit');
});

test('cors: a non-allow-listed origin gets no cors headers', async ({ request }) => {
  const response = await request.get('/healthz', {
    headers: { Origin: 'https://evil.example' },
  });
  expect(response.ok()).toBeTruthy();
  expect(response.headers()['access-control-allow-origin']).toBeUndefined();

  // Same for a preflight: no credentials travel on a preflight, and
  // with no keys registered the union of allow-lists is empty.
  const preflight = await request.fetch('/healthz', {
    method: 'OPTIONS',
    headers: {
      Origin: 'https://evil.example',
      'Access-Control-Request-Method': 'GET',
    },
  });
  expect(preflight.headers()['access-control-allow-origin']).toBeUndefined();
});

// Live flow: mint a token, upload a file through the SDK from the demo
// page, and assert the `complete` event fires with a file id.
// The live mint → upload → `complete` flow (AC26). Un-skipped at
// assembly (2026-12-08): all prerequisites landed — Stream 2's
// register / API-key / mint endpoints, Stream 3's tus path, and the
// `GET /api/v1/uploads/{id}` status endpoint (gap G-1) — and the tus
// routes accept a minted upload JWT as their credential (see
// `crates/server/src/routes/tus.rs`, `resolve_tus_caller`).
test('sdk end-to-end: mint token, upload via sdk, complete fires with file id', async ({
  page,
  request,
}) => {
  // 1. Register a user (the session cookie lands in this `request`
  //    context) and create a scoped API key with it.
  const register = await request.post('/api/v1/auth/register', {
    data: { email: 'sdk-test@example.com', password: 'correct horse battery staple' },
  });
  expect(register.ok()).toBeTruthy();

  const keyResponse = await request.post('/api/v1/api-keys', {
    headers: await csrfHeaders(request),
    data: { name: 'sdk-e2e', scopes: ['uploads:create'] },
  });
  expect(keyResponse.ok()).toBeTruthy();
  const { data: { api_key: createdKey } } = await keyResponse.json();
  expect(createdKey.key).toBeTruthy();

  // A folder to bind the token to (minting requires a folder id).
  const folderResponse = await request.post('/api/v1/folders', {
    headers: await csrfHeaders(request),
    data: { kind: 'folder', name: 'sdk-target' },
  });
  expect(folderResponse.ok()).toBeTruthy();
  const { data: folder } = await folderResponse.json();
  expect(folder.id).toBeTruthy();

  // 2. Mint a short-lived upload JWT from the API key.
  const mint = await request.post('/api/v1/tokens/upload', {
    headers: { 'X-API-Key': createdKey.key },
    data: { folder_id: folder.id, operations: ['upload'] },
  });
  expect(mint.ok()).toBeTruthy();
  const { data: { token } } = await mint.json();
  expect(token).toBeTruthy();

  // 3. Drive the demo page: paste the token, attach a file, upload.
  await gotoDemo(page);
  await page.fill('#token', token);
  await page.setInputFiles('#file', {
    name: 'hello.txt',
    mimeType: 'text/plain',
    buffer: Buffer.from('hello from the sdk test'),
  });
  await page.click('#upload');

  // 4. The `complete` event fires with a real file id, and the file
  //    is then searchable by name (the session cookie authenticates
  //    the search; an upload JWT must never authenticate as a user,
  //    so it is not sent here). Content search is not asserted: text
  //    extraction runs as a background job and may lag the upload.
  await expect(page.locator('#log')).toContainText('complete: fileId=', { timeout: 30_000 });
  const complete = await page.evaluate(() => window.__openDriveTest.lastComplete);
  expect(complete).not.toBeNull();
  expect(complete.fileId).toBeTruthy();
  const search = await request.get(`/api/v1/search?q=${encodeURIComponent('hello.txt')}`);
  expect(search.ok()).toBeTruthy();
  const searchBody = await search.json();
  expect(searchBody.data.some((hit: { name: string }) => hit.name === 'hello.txt')).toBe(true);
});
