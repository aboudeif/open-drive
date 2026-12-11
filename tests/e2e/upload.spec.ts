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

test('uploads panel auto-hides once nothing is pending', async ({ page }) => {
  await loginAsNewUser(page);
  await page.goto('/files');
  await page
    .getByTestId('file-input')
    .setInputFiles({ name: 'auto-hide.txt', mimeType: 'text/plain', buffer: Buffer.from('bye') });
  await expect(page.getByTestId('uploads-panel')).toBeVisible();
  await expect(page.getByTestId('file-tile').filter({ hasText: 'auto-hide.txt' })).toBeVisible();
  // Finished rows auto-clear a few seconds after completing (review-
  // fix round item 1), so the panel hides itself once nothing is
  // active, queued or failed-pending.
  await expect(page.getByTestId('uploads-panel')).toHaveCount(0, { timeout: 15_000 });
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

/** Slow every tus PATCH down so the upload stays in flight long
 * enough to pause/cancel it: without the delay a 105 MiB loopback
 * upload finishes in seconds. Only PATCH is delayed; creation,
 * HEAD and the status poll run at full speed. */
async function delayPatchRequests(page: import('@playwright/test').Page, delayMs: number) {
  await page.route('**/api/v1/uploads/*', async (route) => {
    if (route.request().method() === 'PATCH') {
      await new Promise((resolve) => setTimeout(resolve, delayMs));
    }
    await route.continue();
  });
}

async function writeBigFile(testInfo: import('@playwright/test').TestInfo, name: string) {
  const big = Buffer.alloc(TUS_TEST_SIZE_BYTES, 0x61);
  const bigPath = testInfo.outputPath(name);
  await writeFile(bigPath, big);
  return bigPath;
}

test('tus upload in the UI pauses and resumes from the same offset', async ({ page }, testInfo) => {
  test.setTimeout(180_000);
  await loginAsNewUser(page);
  await page.goto('/files');
  await delayPatchRequests(page, 600);

  const bigPath = await writeBigFile(testInfo, 'big-pause.bin');
  await page.getByTestId('file-input').setInputFiles(bigPath);
  const row = page.getByTestId('upload-row').filter({ hasText: 'big-pause.bin' });
  await expect(row).toBeVisible();
  await expect(page.getByTestId('upload-pause')).toBeVisible();

  await page.getByTestId('upload-pause').click();
  await expect(row).toContainText('Paused');
  // While paused no bytes move: the file must not appear, and the
  // row must stay paused (the driver halts after the current chunk).
  await page.waitForTimeout(2000);
  await expect(row).toContainText('Paused');
  await expect(page.getByTestId('file-tile').filter({ hasText: 'big-pause.bin' })).toHaveCount(0);

  await page.getByTestId('upload-resume').click();
  await expect(page.getByTestId('file-tile').filter({ hasText: 'big-pause.bin' })).toBeVisible({
    timeout: 120_000,
  });
});

test('tus upload in the UI cancels and the server session is gone', async ({ page }, testInfo) => {
  test.setTimeout(180_000);
  await loginAsNewUser(page);
  await page.goto('/files');
  await delayPatchRequests(page, 600);

  const bigPath = await writeBigFile(testInfo, 'big-cancel.bin');
  await page.getByTestId('file-input').setInputFiles(bigPath);
  const row = page.getByTestId('upload-row').filter({ hasText: 'big-cancel.bin' });
  await expect(row).toBeVisible();
  await expect(page.getByTestId('upload-cancel')).toBeVisible();

  // Read the persisted session before cancelling: the panel forgets
  // the record on cancel, so the URL must be captured first. Poll
  // until the mirror loop has written it (the row appears first).
  await expect
    .poll(async () => page.evaluate(() => localStorage.getItem('open-drive-uploads')), {
      timeout: 10_000,
    })
    .toBeTruthy();
  const persisted = await page.evaluate(() => localStorage.getItem('open-drive-uploads'));
  expect(persisted, 'session must be persisted before cancel').toBeTruthy();
  const uploadUrl = (JSON.parse(persisted!) as Array<{ upload_url: string }>)[0].upload_url;
  expect(uploadUrl, 'persisted record carries the upload URL').toBeTruthy();

  await page.getByTestId('upload-cancel').click();
  await expect(row).toContainText('Canceled');
  await page.waitForTimeout(2000);
  await expect(page.getByTestId('file-tile').filter({ hasText: 'big-cancel.bin' })).toHaveCount(0);

  // The server session is terminated: its staging file and row are
  // gone, so the status read is a 404 — no orphaned staged upload.
  const status = await page.request.get(uploadUrl);
  expect(status.status(), 'cancelled session must be gone server-side').toBe(404);
});

test('tus upload interrupted by a refresh resumes from the server offset', async ({
  page,
}, testInfo) => {
  test.setTimeout(240_000);
  await loginAsNewUser(page);
  await page.goto('/files');

  // Record every PATCH offset, so the test can prove the post-refresh
  // resume starts at the server's offset instead of byte zero.
  const patchOffsets: number[] = [];
  await page.route('**/api/v1/uploads/*', async (route) => {
    const request = route.request();
    if (request.method() === 'PATCH') {
      patchOffsets.push(Number(request.headers()['upload-offset']));
      await new Promise((resolve) => setTimeout(resolve, 600));
    }
    await route.continue();
  });

  const bigPath = await writeBigFile(testInfo, 'big-refresh.bin');
  await page.getByTestId('file-input').setInputFiles(bigPath);
  const row = page.getByTestId('upload-row').filter({ hasText: 'big-refresh.bin' });
  await expect(row).toBeVisible();

  // Wait until at least one chunk is on the server and persisted,
  // then pause: while paused no more chunks land, so the persisted
  // offset below is exactly the offset the resume must start from.
  await expect
    .poll(async () => {
      const raw = await page.evaluate(() => localStorage.getItem('open-drive-uploads'));
      if (!raw) return 0;
      const records = JSON.parse(raw) as Array<{ uploaded_bytes: number }>;
      return records[0]?.uploaded_bytes ?? 0;
    }, { timeout: 30_000 })
    .toBeGreaterThan(0);
  await page.getByTestId('upload-pause').click();
  await expect(row).toContainText('Paused');
  const persistedOffset = await page.evaluate(() => {
    const raw = localStorage.getItem('open-drive-uploads');
    if (!raw) return 0;
    return (JSON.parse(raw) as Array<{ uploaded_bytes: number }>)[0]?.uploaded_bytes ?? 0;
  });
  expect(persistedOffset, 'a chunk must be persisted before the refresh').toBeGreaterThan(0);

  // The refresh kills the page mid-upload; the route stays registered
  // across the reload, so the resumed upload is slowed the same way.
  const offsetsBeforeReload = patchOffsets.length;
  await page.reload();
  await expect(page.getByTestId('file-browser')).toBeVisible();
  const recovered = page.getByTestId('upload-row').filter({ hasText: 'big-refresh.bin' });
  await expect(recovered).toBeVisible();
  await expect(recovered).toContainText('Interrupted');
  await expect(page.getByTestId('upload-resume')).toBeVisible();

  // Resume re-selects the same file (browsers cannot restore a file
  // handle across a reload); the button opens the picker.
  const chooserPromise = page.waitForEvent('filechooser');
  await page.getByTestId('upload-resume').click();
  await (await chooserPromise).setFiles(bigPath);

  await expect(page.getByTestId('file-tile').filter({ hasText: 'big-refresh.bin' })).toBeVisible({
    timeout: 120_000,
  });
  // The first PATCH after the reload must carry the persisted offset
  // — the upload resumed, it did not restart from zero.
  const postReloadOffsets = patchOffsets.slice(offsetsBeforeReload);
  expect(postReloadOffsets.length, 'resume must send at least one chunk').toBeGreaterThan(0);
  expect(postReloadOffsets[0], 'first resumed chunk starts at the server offset').toBe(
    persistedOffset,
  );
});
