// Share-link flows (doc 02 FR-S1–S4, AC16/AC17).
//
// - Create a viewer link in the UI, open it as an anonymous visitor:
//   the file is visible and downloadable.
// - A link with hide_download hides the download button.
// - Revoke the link: the anonymous visitor is denied afterwards.
// - A password-protected link asks for the password first.
import { expect, test } from '@playwright/test';
import { loginAsNewUser } from './helpers/auth';
import { createShareViaApi, uploadViaApi } from './helpers/api';

// Manually created browser contexts do not inherit the config baseURL,
// so anonymous visits use an absolute URL built from the same env var.
const BASE_URL = process.env.E2E_BASE_URL ?? 'http://127.0.0.1:3000';

test('viewer link: anonymous visitor sees and can download the file', async ({
  page,
  browser,
}) => {
  await loginAsNewUser(page);
  const file = await uploadViaApi(page.request, 'shared.txt', Buffer.from('shared content'));
  await page.goto('/files');
  const row = page.getByTestId('file-tile').filter({ hasText: file.name });
  await row.getByTestId('file-share').click();
  await page.getByTestId('share-role').selectOption('viewer');
  await page.getByTestId('share-create').click();
  const linkInput = page.getByTestId('share-link');
  await expect(linkInput).toBeVisible();
  const link = await linkInput.inputValue();
  expect(link).toContain('/s/');

  const anon = await browser.newContext();
  const anonPage = await anon.newPage();
  await anonPage.goto(`${BASE_URL}${link}`);
  await expect(anonPage.getByTestId('share-preview')).toBeVisible();
  await expect(anonPage.getByTestId('share-download')).toBeVisible();
  await anon.close();
});

test('hide_download hides the download button for viewers', async ({ page, browser }) => {
  await loginAsNewUser(page);
  const file = await uploadViaApi(page.request, 'hidden-dl.txt', Buffer.from('x'));
  const { token } = await createShareViaApi(page.request, file.id, 'viewer', {
    hide_download: true,
  });
  const anon = await browser.newContext();
  const anonPage = await anon.newPage();
  await anonPage.goto(`${BASE_URL}/s/${token}`);
  await expect(anonPage.getByTestId('share-preview')).toBeVisible();
  await expect(anonPage.getByTestId('share-download')).toHaveCount(0);
  await anon.close();
});

test('revoked link denies the anonymous visitor', async ({ page, browser }) => {
  await loginAsNewUser(page);
  const file = await uploadViaApi(page.request, 'revoked.txt', Buffer.from('x'));
  await page.goto('/files');
  const row = page.getByTestId('file-tile').filter({ hasText: file.name });
  await row.getByTestId('file-share').click();
  await page.getByTestId('share-create').click();
  const link = await page.getByTestId('share-link').inputValue();

  const anon = await browser.newContext();
  const anonPage = await anon.newPage();
  await anonPage.goto(`${BASE_URL}${link}`);
  await expect(anonPage.getByTestId('share-preview')).toBeVisible();

  await page.getByTestId('share-revoke').first().click();
  // Wait for the revoke to land before the anonymous visitor reloads.
  await expect(page.getByTestId('share-revoke')).toHaveCount(0);
  await anonPage.goto(`${BASE_URL}${link}`);
  await expect(anonPage.getByRole('alert')).toBeVisible();
  await anon.close();
});

test('password-protected link asks for the password first', async ({ page, browser }) => {
  await loginAsNewUser(page);
  const file = await uploadViaApi(page.request, 'locked.txt', Buffer.from('x'));
  const { token } = await createShareViaApi(page.request, file.id, 'viewer', {
    password: 'share-secret-1',
  });
  const anon = await browser.newContext();
  const anonPage = await anon.newPage();
  await anonPage.goto(`${BASE_URL}/s/${token}`);
  await expect(anonPage.getByTestId('share-unlock-password')).toBeVisible();
  await anonPage.getByTestId('share-unlock-password').fill('wrong-password');
  await anonPage.getByTestId('share-unlock').click();
  await expect(anonPage.getByRole('alert')).toBeVisible();
  await anonPage.getByTestId('share-unlock-password').fill('share-secret-1');
  await anonPage.getByTestId('share-unlock').click();
  await expect(anonPage.getByTestId('share-download')).toBeVisible();
  await anon.close();
});

test('uploader (file-drop) link shows an upload box and no listing', async ({
  page,
  browser,
}) => {
  await loginAsNewUser(page);
  const file = await uploadViaApi(page.request, 'drop-target.txt', Buffer.from('x'));
  const { token } = await createShareViaApi(page.request, file.id, 'uploader');
  const anon = await browser.newContext();
  const anonPage = await anon.newPage();
  await anonPage.goto(`${BASE_URL}/s/${token}`);
  await expect(anonPage.getByTestId('share-file-input')).toBeVisible();
  await expect(anonPage.getByTestId('file-tile')).toHaveCount(0);
  await expect(anonPage.getByTestId('file-list')).toHaveCount(0);
  await anonPage
    .getByTestId('share-file-input')
    .setInputFiles({ name: 'dropped.txt', mimeType: 'text/plain', buffer: Buffer.from('dropped') });
  await expect(anonPage.getByRole('status')).toBeVisible();
  await anon.close();
});
