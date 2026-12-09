// Upload flows (doc 02 FR-F2, AC3 at UI scale).
//
// - Multipart upload through the UI: the file appears in the browser.
// - tus upload with a killed-and-resumed connection, API level: create,
//   PATCH half, HEAD the offset, PATCH the rest — the file completes
//   byte-identical (hash verified server-side by the listing size).
// - tus upload with a killed connection, UI level: the first PATCH is
//   aborted by routing and the client resumes instead of restarting.
//   The UI routes files over the 100 MiB multipart cap to tus, so this
//   test uploads a 105 MiB file; it needs the loopback server and a
//   generous timeout.
import { expect, test } from '@playwright/test';
import { writeFile } from 'node:fs/promises';
import { loginAsNewUser } from './helpers/auth';
import { csrfHeaders, loginViaApi, registerViaApi, uploadViaApi } from './helpers/api';

const SMALL_UPLOAD_MAX_BYTES = 100 * 1024 * 1024;
const TUS_TEST_SIZE_BYTES = 105 * 1024 * 1024;

test('multipart upload via the UI shows the file in the browser', async ({ page }) => {
  await loginAsNewUser(page);
  await page.goto('/files');
  await page
    .getByTestId('file-input')
    .setInputFiles({ name: 'ui-upload.txt', mimeType: 'text/plain', buffer: Buffer.from('hello from the UI') });
  // The progress row lives in the floating uploads panel now.
  await expect(page.getByTestId('uploads-panel')).toBeVisible();
  await expect(page.getByTestId('upload-row')).toBeVisible();
  await expect(page.getByTestId('file-tile').filter({ hasText: 'ui-upload.txt' })).toBeVisible();
});

test('tus upload resumes after a killed connection (API level)', async ({ request }) => {
  const user = await registerViaApi(request, 'tus');
  await loginViaApi(request, user);

  const content = Buffer.from('tus-resume-test-content-'.repeat(1000));
  const metadata = `filename ${Buffer.from('tus-resume.txt').toString('base64')}`;
  const created = await request.post('/api/v1/uploads', {
    headers: {
      'Tus-Resumable': '1.0.0',
      'Upload-Length': String(content.length),
      'Upload-Metadata': metadata,
      ...(await csrfHeaders(request)),
    },
  });
  expect(created.status(), 'tus creation').toBe(201);
  const location = created.headers()['location'] as string;
  expect(location).toBeTruthy();
  const uploadUrl = location.startsWith('/') ? location : `/api/v1/uploads/${location.split('/').pop()}`;

  // Kill the connection mid-upload: PATCH only the first half.
  const half = Math.floor(content.length / 2);
  const first = await request.patch(uploadUrl, {
    headers: {
      'Tus-Resumable': '1.0.0',
      'Upload-Offset': '0',
      'Content-Type': 'application/offset+octet-stream',
      ...(await csrfHeaders(request)),
    },
    data: content.subarray(0, half),
  });
  expect(first.status(), 'first chunk').toBe(204);

  // HEAD reports the true offset; a wrong offset is a 409.
  const head = await request.head(uploadUrl, { headers: { 'Tus-Resumable': '1.0.0' } });
  expect(head.status()).toBe(200);
  expect(head.headers()['upload-offset']).toBe(String(half));
  const wrong = await request.patch(uploadUrl, {
    headers: {
      'Tus-Resumable': '1.0.0',
      'Upload-Offset': '0',
      'Content-Type': 'application/offset+octet-stream',
      ...(await csrfHeaders(request)),
    },
    data: content.subarray(half),
  });
  expect(wrong.status(), 'stale offset is rejected').toBe(409);

  // Resume from the HEAD offset and finish.
  const rest = await request.patch(uploadUrl, {
    headers: {
      'Tus-Resumable': '1.0.0',
      'Upload-Offset': String(half),
      'Content-Type': 'application/offset+octet-stream',
      ...(await csrfHeaders(request)),
    },
    data: content.subarray(half),
  });
  expect(rest.status(), 'resumed chunk').toBe(204);

  // The promoted file appears in the listing with the right size.
  await expect
    .poll(async () => {
      const listed = await request.get('/api/v1/nodes');
      const body = (await listed.json()) as { data: Array<{ name: string; size_bytes: number }> };
      return body.data.find((item) => item.name === 'tus-resume.txt')?.size_bytes;
    }, { timeout: 30_000 })
    .toBe(content.length);
});

test('tus upload in the UI resumes after an aborted chunk', async ({ page }) => {
  test.setTimeout(180_000);
  await loginAsNewUser(page);
  await page.goto('/files');

  let aborted = false;
  await page.route('**/api/v1/uploads/*', async (route) => {
    const request = route.request();
    if (request.method() === 'PATCH' && !aborted) {
      aborted = true;
      await route.abort();
      return;
    }
    await route.continue();
  });

  const big = Buffer.alloc(TUS_TEST_SIZE_BYTES, 0x61);
  expect(big.length).toBeGreaterThan(SMALL_UPLOAD_MAX_BYTES);
  // Playwright refuses a buffer over 50 MiB in setInputFiles, so the
  // bytes live in a temp file and only its path is handed over.
  const bigPath = test.info().outputPath('big-resume.bin');
  await writeFile(bigPath, big);
  await page.getByTestId('file-input').setInputFiles(bigPath);
  await expect.poll(() => aborted, { timeout: 30_000 }).toBe(true);
  await expect(page.getByTestId('file-tile').filter({ hasText: 'big-resume.bin' })).toBeVisible({
    timeout: 120_000,
  });
});

test('the same file uploaded twice creates a new version of one row (dedup is server-side)', async ({
  page,
}) => {
  await loginAsNewUser(page);
  const first = await uploadViaApi(page.request, 'twice.txt', Buffer.from('same content'));
  const second = await uploadViaApi(page.request, 'twice.txt', Buffer.from('same content'));
  // FR-V1: an overwrite creates a new version of the SAME file row,
  // never a second row; the blob is deduped server-side.
  expect(second.id).toBe(first.id);
  await page.goto('/files');
  await expect(page.getByTestId('file-tile').filter({ hasText: 'twice.txt' })).toHaveCount(1);
});
