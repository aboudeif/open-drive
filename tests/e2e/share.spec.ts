// Share-link flows (doc 02 FR-S1–S4, AC16/AC17).
//
// - Create a viewer link in the UI, open it as an anonymous visitor:
//   the file is visible and downloadable.
// - A link with hide_download hides the download button.
// - Revoke the link: the anonymous visitor is denied afterwards.
// - A password-protected link asks for the password first.
import { expect, test } from '@playwright/test';
import { loginAsNewUser } from './helpers/auth';
import { createShareViaApi, registerViaApi, uploadViaApi } from './helpers/api';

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
  // Link options (role, password, expiry, limit, label, hide-download)
  // live under the dialog's Advanced tab (review-fix round item 13);
  // the created link itself is shown back on the Share tab.
  await page.getByRole('tab', { name: 'Advanced' }).click();
  await page.getByTestId('share-role').selectOption('viewer');
  await page.getByTestId('share-create').click();
  await page.getByRole('tab', { name: 'Share' }).click();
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
  await page.getByRole('tab', { name: 'Advanced' }).click();
  await page.getByTestId('share-create').click();
  await page.getByRole('tab', { name: 'Share' }).click();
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

test('share by email: lookup matches a user; unknown email shows not-found', async ({
  page,
  request,
}) => {
  await loginAsNewUser(page);
  // Isolated request context: registering the grantee via page.request
  // would overwrite the page session with the grantee, and the grant
  // would 422 as share.grant_self (the caller cannot share with self).
  const other = await registerViaApi(request, 'e2e-grantee');
  const file = await uploadViaApi(page.request, 'email-shared.txt', Buffer.from('x'));
  await page.goto('/files');
  const row = page.getByTestId('file-tile').filter({ hasText: file.name });
  await row.getByTestId('file-share').click();

  // Unknown email: not-found state, and Share stays disabled.
  await page.getByTestId('share-grantee-email').fill('nobody@example.invalid');
  await expect(page.getByText('No user with this email.')).toBeVisible();
  await expect(page.getByTestId('share-grant-create')).toBeDisabled();

  // Known email: the matched user is shown by name + email, and the
  // grant can be created; the grant row shows the resolved name, never
  // a raw user id.
  await page.getByTestId('share-grantee-email').fill(other.email);
  await expect(page.getByText(`E2E User (${other.email})`)).toBeVisible();
  await expect(page.getByTestId('share-grant-create')).toBeEnabled();
  await page.getByTestId('share-grant-create').click();
  await expect(page.getByText('Shared.', { exact: true })).toBeVisible();
  const grant = page.getByTestId('share-grant-row').filter({ hasText: other.email });
  await expect(grant).toBeVisible();
  await expect(grant).toContainText('E2E User');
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
