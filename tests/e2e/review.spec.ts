// Review-fix round (2026-12-11) frontend behaviour.
//
// - Launcher (⊞) menu: 3×3 apps grid + "Open in new tab"; no Recent
//   tile (item 14).
// - Account menu → Dashboard page with real stats (item 10).
// - Sort pill replaces the native <select> + order button (item 8).
// - Select-all on every page, wired to the bulk toolbar (item 6).
// - Files page header + New Folder / Upload Files buttons (item 15).
// - Custom date picker in Arabic locale: no native date input, month
//   names via locale keys (item 12).
import { expect, test } from '@playwright/test';
import { loginAsNewUser } from './helpers/auth';
import { uploadViaApi } from './helpers/api';

test('launcher menu is a 3x3 apps grid with Open in new tab and no Recent tile', async ({
  page,
}) => {
  await loginAsNewUser(page);
  await page.getByTestId('launcher-toggle').click();
  const menu = page.getByTestId('launcher-menu');
  await expect(menu).toBeVisible();
  for (const label of [
    'Files',
    'Images',
    'Music',
    'Videos',
    'Activity',
    'Favorites',
    'Settings',
    'Storage',
    'Shared with me',
  ]) {
    await expect(menu.getByRole('menuitem', { name: label })).toBeVisible();
  }
  await expect(menu.getByRole('menuitem', { name: 'Recent' })).toHaveCount(0);

  const [popup] = await Promise.all([
    page.waitForEvent('popup'),
    page.getByTestId('launcher-open-new-tab').click(),
  ]);
  await expect(popup).toHaveURL(page.url());
  await popup.close();

  await page.getByTestId('launcher-toggle').click();
  await expect(menu).toBeVisible();
  await menu.getByRole('menuitem', { name: 'Images' }).click();
  await expect(page).toHaveURL(/\/images/);
});

test('account menu opens the Dashboard with real stats', async ({ page }) => {
  await loginAsNewUser(page);
  await uploadViaApi(page.request, 'dash-file.txt', Buffer.from('x'));
  await page.getByTestId('settings-menu-toggle').click();
  await page.getByTestId('account-menu-dashboard').click();
  await expect(page).toHaveURL(/\/dashboard/);
  await expect(page.getByRole('heading', { name: 'Dashboard' })).toBeVisible();
  // Real data only: the counts render from GET /dashboard/stats.
  await expect(page.locator('.dashboard-count').first()).toBeVisible();
  await expect(page.locator('.dashboard-count').filter({ hasText: 'Files' })).toBeVisible();
  await expect(page.getByRole('heading', { name: 'Storage by category' })).toBeVisible();
  await expect(page.getByRole('heading', { name: 'Activity in the last 7 days' })).toBeVisible();
  await expect(page.getByRole('heading', { name: 'Recent uploads' })).toBeVisible();
  await expect(page.getByText('dash-file.txt')).toBeVisible();
});

test('sort pill switches the Files order to Name', async ({ page }) => {
  await loginAsNewUser(page);
  await uploadViaApi(page.request, 'z-sort.txt', Buffer.from('z'));
  await uploadViaApi(page.request, 'a-sort.txt', Buffer.from('a'));
  await page.goto('/files');
  const tiles = page.getByTestId('file-tile');
  await expect(tiles.filter({ hasText: 'z-sort.txt' })).toBeVisible();
  await expect(tiles.filter({ hasText: 'a-sort.txt' })).toBeVisible();

  await page.getByTestId('sort-pill').click();
  await page.getByTestId('sort-option-name').click();
  await expect(tiles.first()).toContainText('a-sort.txt');
  await expect(tiles.nth(1)).toContainText('z-sort.txt');
});

test('select-all selects the page and shows the bulk toolbar', async ({ page }) => {
  await loginAsNewUser(page);
  await uploadViaApi(page.request, 'sel-one.txt', Buffer.from('1'));
  await uploadViaApi(page.request, 'sel-two.txt', Buffer.from('2'));
  await page.goto('/files');
  await expect(page.getByTestId('file-tile')).toHaveCount(2);

  await page.getByTestId('select-all').first().check();
  await expect(page.getByTestId('selection-toolbar')).toBeVisible();
  await expect(page.getByTestId('selection-toolbar')).toContainText('2');
});

test('Files page header, subtitle and New Folder / Upload Files buttons', async ({
  page,
}) => {
  await loginAsNewUser(page);
  await expect(page.getByRole('heading', { name: 'Files' })).toBeVisible();
  await expect(page.getByText('Manage and access your files in one place.')).toBeVisible();
  await expect(page.getByTestId('header-new-folder-button')).toBeVisible();
  await expect(page.getByTestId('header-upload-files-button')).toBeVisible();
  // Drop zone text matches the reference.
  await expect(page.getByText('Drop files here to upload')).toBeVisible();
  await expect(page.getByText('or click to browse your files')).toBeVisible();
});

test('date picker in Arabic: no native date input, Arabic month names', async ({
  page,
}) => {
  await loginAsNewUser(page);
  const file = await uploadViaApi(page.request, 'dated.txt', Buffer.from('x'));
  // Switch the app language to Arabic from the account menu.
  await page.getByTestId('settings-menu-toggle').click();
  await page.getByTestId('settings-menu-language-ar').click();
  await page.goto('/files');
  const row = page.getByTestId('file-tile').filter({ hasText: file.name });
  await row.getByTestId('file-share').click();
  // Advanced tab (second tab in the share dialog).
  await page.locator('.share-tabs button').nth(1).click();
  await page.getByTestId('share-expiry-toggle').click();
  const popover = page.locator('.date-picker-popover');
  await expect(popover).toBeVisible();
  // The month label is the current month in Arabic (locale keys, not
  // the native input — which renders garbled in Arabic, item 12).
  const arabicMonths = [
    'يناير',
    'فبراير',
    'مارس',
    'أبريل',
    'مايو',
    'يونيو',
    'يوليو',
    'أغسطس',
    'سبتمبر',
    'أكتوبر',
    'نوفمبر',
    'ديسمبر',
  ];
  const expectedMonth = arabicMonths[new Date().getMonth()];
  await expect(popover).toContainText(expectedMonth);
  await expect(page.locator('input[type="date"]')).toHaveCount(0);
});
