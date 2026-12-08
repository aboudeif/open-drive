// UI login helper for the e2e specs.
import { expect, type Page } from '@playwright/test';
import { loginViaApi, registerViaApi, type TestUser } from './api';

/**
 * Register a fresh user via the API, then land on /files.
 * Registration may or may not set the session cookie (Stream 2's
 * choice); if /files redirects to /login, the UI login form is used.
 */
export async function loginAsNewUser(page: Page): Promise<TestUser> {
  const user = await registerViaApi(page.request, 'e2e');
  await page.goto('/files');
  if (page.url().includes('/login')) {
    await page.getByTestId('login-email').fill(user.email);
    await page.getByTestId('login-password').fill(user.password);
    await page.getByTestId('login-submit').click();
    await expect(page).toHaveURL(/\/files/);
  } else {
    await expect(page).toHaveURL(/\/files/);
    await expect(page.getByTestId('file-browser')).toBeVisible();
  }
  return user;
}

/** Log in as an already-registered user through the UI form. */
export async function loginViaUi(page: Page, user: TestUser): Promise<void> {
  await page.goto('/login');
  await page.getByTestId('login-email').fill(user.email);
  await page.getByTestId('login-password').fill(user.password);
  await page.getByTestId('login-submit').click();
  await expect(page).toHaveURL(/\/files/);
}

export { loginViaApi };
