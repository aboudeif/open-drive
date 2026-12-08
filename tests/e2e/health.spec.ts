import { expect, test } from '@playwright/test';

// Foundation smoke test (Stream 1): the server starts, answers /healthz,
// and serves the frontend placeholder or built UI at /. Stream 7 adds the
// real user-journey tests in this directory.
test('health endpoint answers ok', async ({ request }) => {
  const response = await request.get('/healthz');
  expect(response.ok()).toBeTruthy();
  expect(await response.json()).toEqual({ status: 'ok' });
});

test('root serves html', async ({ page }) => {
  const response = await page.goto('/');
  expect(response?.ok()).toBeTruthy();
  const contentType = response?.headers()['content-type'] ?? '';
  expect(contentType).toContain('text/html');
});
