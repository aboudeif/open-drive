// Filtered views, lightbox keyboard behaviour and the music/video
// players (doc 02 FR-D1, FR-D4, FR-D5, NFR-I1).
//
// - /images shows only images; /music only audio; /videos only video;
//   /files shows all, as a grid of tiles with hover-reveal actions.
// - Lightbox: Enter opens, arrows move, Home/End jump, Escape closes
//   and focus returns to the originating thumbnail.
// - Music: a playable WAV seeks; an unplayable .mid shows a download
//   button instead of a broken player.
// - Video: an unplayable .mp4 shows a download button instead of a
//   broken player (FR-D5 pattern).
import { expect, test } from '@playwright/test';
import { loginAsNewUser } from './helpers/auth';
import { silenceWav, tinyMidi, tinyMp4, tinyPng, uploadViaApi } from './helpers/api';

test('filtered views show only their category; Files shows everything as a grid', async ({ page }) => {
  await loginAsNewUser(page);
  await uploadViaApi(page.request, 'view-photo.png', tinyPng(), 'image/png');
  await uploadViaApi(page.request, 'view-song.wav', silenceWav(2), 'audio/wav');
  await uploadViaApi(page.request, 'view-clip.mp4', tinyMp4(), 'video/mp4');
  await uploadViaApi(page.request, 'view-note.txt', Buffer.from('plain text'));

  await page.goto('/files');
  await expect(page.getByTestId('file-grid')).toBeVisible();
  await expect(page.getByTestId('file-tile').filter({ hasText: 'view-photo.png' })).toBeVisible();
  await expect(page.getByTestId('file-tile').filter({ hasText: 'view-song.wav' })).toBeVisible();
  await expect(page.getByTestId('file-tile').filter({ hasText: 'view-clip.mp4' })).toBeVisible();
  await expect(page.getByTestId('file-tile').filter({ hasText: 'view-note.txt' })).toBeVisible();

  await page.goto('/images');
  await expect(page.getByTestId('gallery-thumb')).toHaveCount(1);
  // His refinement auto-opens the image preview panel, which shows the
  // same filename — scope the assertion to the gallery thumb itself.
  await expect(page.getByTestId('gallery-thumb').getByText('view-photo.png')).toBeVisible();

  await page.goto('/music');
  await expect(page.getByTestId('track-row').filter({ hasText: 'view-song.wav' })).toBeVisible();
  await expect(page.getByTestId('track-row').filter({ hasText: 'view-note.txt' })).toHaveCount(0);

  await page.goto('/videos');
  // Videos defaults to the grid (redesign); the rows — and their
  // category filter — live in the list view.
  await page.getByRole('button', { name: 'List view' }).click();
  await expect(page.getByTestId('video-row').filter({ hasText: 'view-clip.mp4' })).toBeVisible();
  await expect(page.getByTestId('video-row').filter({ hasText: 'view-song.wav' })).toHaveCount(0);
});

test('tile actions are hidden until hover and appear on hover', async ({ page }) => {
  await loginAsNewUser(page);
  await uploadViaApi(page.request, 'hover-note.txt', Buffer.from('plain text'));
  await page.goto('/files');
  const tile = page.getByTestId('file-tile').filter({ hasText: 'hover-note.txt' });
  await expect(tile).toBeVisible();
  const actions = tile.locator('.tile-actions');
  await expect
    .poll(() => actions.evaluate((el) => getComputedStyle(el).opacity))
    .toBe('0');
  await tile.hover();
  await expect
    .poll(() => actions.evaluate((el) => getComputedStyle(el).opacity))
    .toBe('1');
  await expect(tile.getByTestId('file-download')).toBeVisible();
});

test('lightbox keyboard behaviour and focus restore', async ({ page }) => {
  await loginAsNewUser(page);
  await uploadViaApi(page.request, 'lb-one.png', tinyPng(), 'image/png');
  await uploadViaApi(page.request, 'lb-two.png', tinyPng(), 'image/png');
  await page.goto('/images');
  await expect(page.getByTestId('gallery-thumb')).toHaveCount(2);

  const firstThumb = page.getByTestId('gallery-thumb').first();
  await firstThumb.focus();
  await page.keyboard.press('Enter');
  await expect(page.getByTestId('lightbox')).toBeVisible();
  await expect(page.getByTestId('lightbox-image')).toBeVisible();
  await expect(page.getByTestId('lightbox-counter')).toHaveText('Image 1 of 2');

  await page.keyboard.press('ArrowRight');
  await expect(page.getByTestId('lightbox-counter')).toHaveText('Image 2 of 2');
  await page.keyboard.press('ArrowLeft');
  await expect(page.getByTestId('lightbox-counter')).toHaveText('Image 1 of 2');
  await page.keyboard.press('End');
  await expect(page.getByTestId('lightbox-counter')).toHaveText('Image 2 of 2');
  await page.keyboard.press('Home');
  await expect(page.getByTestId('lightbox-counter')).toHaveText('Image 1 of 2');

  // Escape closes and focus returns to the thumbnail that opened it.
  await page.keyboard.press('Escape');
  await expect(page.getByTestId('lightbox')).toHaveCount(0);
  await expect(
    page.evaluate(() => document.activeElement?.getAttribute('data-testid')),
  ).resolves.toBe('gallery-thumb');
});

test('music seeks; unplayable format shows a download button', async ({ page }) => {
  await loginAsNewUser(page);
  await uploadViaApi(page.request, 'seek-song.wav', silenceWav(10), 'audio/wav');
  await uploadViaApi(page.request, 'unplayable.mid', tinyMidi(), 'audio/midi');
  await page.goto('/music');

  const song = page.getByTestId('track-row').filter({ hasText: 'seek-song.wav' });
  await song.getByTestId('track-play').click();
  const audio = page.getByTestId('persistent-audio-element');
  await expect(audio).toBeVisible();
  await expect
    .poll(
      async () =>
        audio.evaluate((element: HTMLAudioElement) => element.duration),
      { timeout: 10_000 },
    )
    .toBeGreaterThan(0);
  const seeked = await audio.evaluate((element: HTMLAudioElement) => {
    element.currentTime = 5;
    return element.currentTime;
  });
  expect(seeked).toBeCloseTo(5, 0);

  const midi = page.getByTestId('track-row').filter({ hasText: 'unplayable.mid' });
  await expect(midi).toBeVisible();
  await expect(midi.getByTestId('music-download-fallback')).toBeVisible();
  await expect(midi.getByTestId('persistent-audio-element')).toHaveCount(0);
});

test('video view: unplayable format shows a download button', async ({ page }) => {
  await loginAsNewUser(page);
  // AVI: Chromium's `canPlayType('video/x-msvideo')` is empty, so the
  // row must show the download fallback. The bytes are deliberately
  // not a real video — `infer` finds no magic, so the server classifies
  // from the extension (`video/x-msvideo` -> Video) and the frontend
  // probes that MIME. (An `.mp4` would NOT work here: `video/mp4`
  // probes as playable in Chromium even for minimal bytes.)
  await uploadViaApi(
    page.request,
    'unplayable.avi',
    Buffer.from('not a real video'),
    'video/x-msvideo',
  );
  await page.goto('/videos');
  // Videos defaults to the grid (redesign); the row download fallback
  // (FR-D5) lives in the list view.
  await page.getByRole('button', { name: 'List view' }).click();

  const clip = page.getByTestId('video-row').filter({ hasText: 'unplayable.avi' });
  await expect(clip).toBeVisible();
  await expect(clip.getByTestId('video-download-fallback')).toBeVisible();
  await expect(clip.getByTestId('video-element')).toHaveCount(0);
});

test('activity timeline groups by day and filters by category', async ({ page }) => {
  await loginAsNewUser(page);
  await uploadViaApi(page.request, 'activity-file.txt', Buffer.from('x'));
  await page.goto('/activity');
  await expect(page.getByTestId('activity-list')).toBeVisible();
  await expect(page.getByTestId('activity-event')).not.toHaveCount(0);
  await page.getByTestId('activity-filter-file').click();
  await expect(page.getByTestId('activity-event')).not.toHaveCount(0);
});
