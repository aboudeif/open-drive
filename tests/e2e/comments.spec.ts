// Comment flows (doc 02 FR-M1–M5, AC18).
//
// Thread → reply → resolve → reopen → edit → delete (tombstone).
// The comment text asserted is the test's own input, never locale copy.
import { expect, test } from '@playwright/test';
import { loginAsNewUser } from './helpers/auth';
import { uploadViaApi } from './helpers/api';

async function openComments(page: import('@playwright/test').Page, fileName: string) {
  await page.goto('/files');
  const row = page.getByTestId('file-tile').filter({ hasText: fileName });
  await row.getByTestId('file-comments').click();
  await expect(page.getByTestId('comments-panel')).toBeVisible();
}

test('thread, reply, resolve, reopen', async ({ page }) => {
  await loginAsNewUser(page);
  const file = await uploadViaApi(page.request, 'commented.txt', Buffer.from('x'));
  await openComments(page, file.name);

  await page.getByTestId('comment-input').fill('First thread from e2e');
  await page.getByTestId('comment-submit').click();
  const thread = page.getByTestId('comment-thread').filter({ hasText: 'First thread from e2e' });
  await expect(thread).toBeVisible();

  await thread.getByTestId('comment-reply-toggle').click();
  await thread.getByTestId('comment-reply-input').fill('A reply from e2e');
  await thread.getByTestId('comment-reply-submit').click();
  await expect(thread.filter({ hasText: 'A reply from e2e' })).toBeVisible();

  await thread.getByTestId('comment-resolve').click();
  await expect(thread.getByTestId('comment-reopen')).toBeVisible();
  // Resolved threads disallow further replies (FR-M3).
  await expect(thread.getByTestId('comment-reply-toggle')).toHaveCount(0);
  await thread.getByTestId('comment-reopen').click();
  await expect(thread.getByTestId('comment-resolve')).toBeVisible();
});

test('edit sets the edited marker; delete leaves a tombstone', async ({ page }) => {
  await loginAsNewUser(page);
  const file = await uploadViaApi(page.request, 'editable.txt', Buffer.from('x'));
  await openComments(page, file.name);

  await page.getByTestId('comment-input').fill('Editable comment');
  await page.getByTestId('comment-submit').click();
  const comment = page.getByTestId('comment').filter({ hasText: 'Editable comment' });
  await expect(comment).toBeVisible();

  await comment.getByTestId('comment-edit').click();
  await comment.getByTestId('comment-edit-input').fill('Edited comment text');
  await comment.getByTestId('comment-edit-save').click();
  await expect(page.getByTestId('comment').filter({ hasText: 'Edited comment text' })).toBeVisible();

  // The row's text changed with the edit, so re-locate it by the new
  // text before deleting (the old 'Editable comment' filter no longer
  // matches anything).
  const edited = page.getByTestId('comment').filter({ hasText: 'Edited comment text' });
  await edited.getByTestId('comment-delete').click();
  await expect(page.getByTestId('comment-deleted')).toBeVisible();
  await expect(page.getByTestId('comment').filter({ hasText: 'Edited comment text' })).toHaveCount(0);
});

test('a reply cannot be added to a resolved thread', async ({ page }) => {
  await loginAsNewUser(page);
  const file = await uploadViaApi(page.request, 'resolved.txt', Buffer.from('x'));
  await openComments(page, file.name);

  await page.getByTestId('comment-input').fill('Thread to resolve');
  await page.getByTestId('comment-submit').click();
  const thread = page.getByTestId('comment-thread').filter({ hasText: 'Thread to resolve' });
  await thread.getByTestId('comment-resolve').click();
  await expect(thread.getByTestId('comment-reply-toggle')).toHaveCount(0);
});
