// Search flows (doc 02 FR-Q1–Q4, AC23).
//
// - Name search finds by file name.
// - Content search finds by extracted text (the extraction job runs in
//   the background, so the test polls for the content match).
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
  await page.goto('/search');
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
  await page.goto('/search');
  await page.getByTestId('search-input').fill('alpha');

  // The content match needs the background extraction job; poll for it.
  await expect
    .poll(
      async () => (await resultNames(page)).some((name) => name.includes('zebra-notes.txt')),
      { timeout: 60_000 },
    )
    .toBe(true);
  const names = await resultNames(page);
  expect(names[0]).toContain('alpha-report.txt');
  expect(names.some((name) => name.includes('zebra-notes.txt'))).toBe(true);
});

test('punctuation-only query does not error', async ({ page }) => {
  await loginAsNewUser(page);
  await page.goto('/search');
  await page.getByTestId('search-input').fill('!!! ??? (((');
  // Let the debounced request run, then assert no error banner appeared.
  await page.waitForTimeout(1500);
  await expect(page.getByRole('alert')).toHaveCount(0);
});
