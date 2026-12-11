// Search flows (doc 02 FR-Q1–Q4, AC23).
//
// Search is a box embedded on every files page (the Files page is the
// home page); there is no standalone /search page anymore. Search runs
// on debounced text change only — no content-refresh polling — so the
// content test waits for the background extraction job via the API
// before typing, instead of relying on the UI to re-query.
//
// - Name search finds by file name.
// - Content search finds by extracted text (the extraction job runs in
//   the background, so the test polls the API for the content match).
// - Name matches rank above content matches (bm25 name weight 10x).
// - Raw MATCH punctuation must not error the query (FR-Q3): a query of
//   only punctuation returns an empty result, not a 500.
import { expect, test } from '@playwright/test';
import { loginAsNewUser } from './helpers/auth';
import { uploadViaApi } from './helpers/api';

async function resultNames(page: import('@playwright/test').Page): Promise<string[]> {
  return page.getByTestId('search-result').allTextContents();
}

test('search finds by name', async ({ page }) => {
  await loginAsNewUser(page);
  await uploadViaApi(page.request, 'quarterly-budget-2026.txt', Buffer.from('numbers'));
  await page.goto('/files');
  await page.getByTestId('search-input').fill('quarterly-budget');
  await expect(page.getByTestId('search-result').filter({ hasText: 'quarterly-budget-2026.txt' })).toBeVisible();
});

test('search finds by content and ranks name matches first', async ({ page }) => {
  test.setTimeout(90_000);
  await loginAsNewUser(page);
  await uploadViaApi(
    page.request,
    'alpha-report.txt',
    Buffer.from('ordinary words, nothing special'),
  );
  await uploadViaApi(
    page.request,
    'zebra-notes.txt',
    Buffer.from('the alpha quokka hides in this document'),
  );

  // The content match needs the background extraction job; the UI no
  // longer re-runs a search on its own, so poll the API until the
  // content match exists, then type in the box on the Files page.
  await expect
    .poll(
      async () => {
        const res = await page.request.get('/api/v1/search?q=alpha');
        const body = (await res.json()) as { data: Array<{ name: string }> };
        return body.data.some((item) => item.name === 'zebra-notes.txt');
      },
      { timeout: 60_000 },
    )
    .toBe(true);
  await page.goto('/files');
  await page.getByTestId('search-input').fill('alpha');

  await expect(page.getByTestId('search-result').filter({ hasText: 'alpha-report.txt' })).toBeVisible();
  await expect(page.getByTestId('search-result').filter({ hasText: 'zebra-notes.txt' })).toBeVisible();
  const names = await resultNames(page);
  expect(names[0]).toContain('alpha-report.txt');
  expect(names.some((name) => name.includes('zebra-notes.txt'))).toBe(true);
});

test('punctuation-only query does not error', async ({ page }) => {
  await loginAsNewUser(page);
  await page.goto('/files');
  await page.getByTestId('search-input').fill('!!! ??? (((');
  // Let the debounced request run, then assert no error banner appeared.
  await page.waitForTimeout(1500);
  await expect(page.getByRole('alert')).toHaveCount(0);
});

test('empty search shows recent files', async ({ page }) => {
  await loginAsNewUser(page);
  await uploadViaApi(page.request, 'recent-one.txt', Buffer.from('x'));
  await uploadViaApi(page.request, 'recent-two.txt', Buffer.from('y'));
  await page.goto('/files');
  // Activating the box with an empty query shows the recent list
  // (review-fix round item 14: Recent moved out of the launcher
  // menu into search, max 20, each with its file icon).
  await page.getByTestId('search-input').click();
  await expect(
    page.getByTestId('search-recent-item').filter({ hasText: 'recent-one.txt' }),
  ).toBeVisible();
  await expect(
    page.getByTestId('search-recent-item').filter({ hasText: 'recent-two.txt' }),
  ).toBeVisible();
  // Typing switches back to search results.
  await page.getByTestId('search-input').fill('recent-one');
  await expect(
    page.getByTestId('search-result').filter({ hasText: 'recent-one.txt' }),
  ).toBeVisible();
  await expect(page.getByTestId('search-recent-item')).toHaveCount(0);
});
