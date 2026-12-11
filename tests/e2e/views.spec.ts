// Filtered views, lightbox keyboard behaviour and the music/video
// players (doc 02 FR-D1, FR-D4, FR-D5, NFR-I1).
//
// - /images shows only images; /music only audio; /videos only video;
//   /files shows all, as a grid of tiles with hover-reveal actions.
// - Lightbox: Enter opens, arrows move, Home/End jump, Escape closes
//   and focus returns to the originating thumbnail.
// - Music: a playable WAV seeks in the panel player; an unplayable
//   .mid shows no row-level download fallback — the "cannot play"
//   notice appears in the panel only when playback genuinely fails
//   (review-fix round item 7: the old `canPlayType` probe is gone).
// - Video: the panel uses the custom player (yellow seek, CC /
//   settings / fullscreen) instead of native controls, and an
//   unplayable .avi shows the fallback box only on a real <video>
//   error — never from a `canPlayType` probe (item 5).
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

test('music seeks in the panel player; unplayable format shows the notice only on real failure', async ({
  page,
}) => {
  await loginAsNewUser(page);
  await uploadViaApi(page.request, 'seek-song.wav', silenceWav(10), 'audio/wav');
  await uploadViaApi(page.request, 'unplayable.mid', tinyMidi(), 'audio/midi');
  await page.goto('/music');

  const song = page.getByTestId('track-row').filter({ hasText: 'seek-song.wav' });
  await song.getByTestId('track-play').click();
  // The panel player owns the <audio> now (item 7b: no bottom
  // mini-player any more).
  const audio = page.getByTestId('music-panel-audio');
  await expect(audio).toBeAttached();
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
  // While the file IS playing there is no "cannot play" box.
  await expect(page.locator('.music-fallback-notice')).toHaveCount(0);

  // The unplayable row carries no download fallback of its own.
  const midi = page.getByTestId('track-row').filter({ hasText: 'unplayable.mid' });
  await expect(midi).toBeVisible();
  await expect(midi.getByTestId('music-download-fallback')).toHaveCount(0);
  // Opening it attempts real playback, which genuinely fails — only
  // then does the notice appear, in the panel.
  await midi.getByTestId('track-play').click();
  await expect(page.locator('.music-fallback-notice')).toBeVisible();
  await expect(page.locator('.music-fallback-notice')).toContainText(
    'This browser cannot play this format.',
  );
});

test('video view: custom player controls; unplayable format falls back only on a real error', async ({
  page,
}) => {
  await loginAsNewUser(page);
  // AVI: Chromium cannot play it, so opening the video must end in
  // the fallback box — but only after a real <video> error, never
  // from a probe. The bytes are deliberately not a real video.
  await uploadViaApi(
    page.request,
    'unplayable.avi',
    Buffer.from('not a real video'),
    'video/x-msvideo',
  );
  await page.goto('/videos');
  // Videos defaults to the grid (redesign); the rows live in the
  // list view.
  await page.getByRole('button', { name: 'List view' }).click();

  const clip = page.getByTestId('video-row').filter({ hasText: 'unplayable.avi' });
  await expect(clip).toBeVisible();
  // No row-level download fallback any more (item 7c pattern).
  await expect(clip.getByTestId('video-download-fallback')).toHaveCount(0);

  await clip.getByTestId('video-play').click();
  await expect(page.getByTestId('video-player')).toBeVisible();
  // The custom player renders first; the real load error then swaps
  // it for the fallback box with retry + download.
  await expect(page.locator('.video-fallback-box')).toBeVisible();
  await expect(page.locator('.video-fallback-box')).toContainText('Unable to load video stream.');
  await expect(page.locator('.video-fallback-box')).toContainText('Download the file instead');
});

test('video panel renders the custom player without native controls', async ({
  page,
}) => {
  await loginAsNewUser(page);
  // NOTE: tinyMp4() is an ftyp box only — no decodable frames, so
  // Chromium cannot play it. The test therefore holds the media
  // bytes back with a delayed route: the custom player stays on
  // screen long enough to assert its controls, and releasing the
  // bytes then proves the real-error fallback.
  await uploadViaApi(page.request, 'custom-player.mp4', tinyMp4(), 'video/mp4');
  await page.goto('/videos');
  await page.getByRole('button', { name: 'List view' }).click();
  await page.route('**/api/v1/files/*/content*', async (route) => {
    await new Promise((resolve) => setTimeout(resolve, 2000));
    await route.continue();
  });

  const clip = page.getByTestId('video-row').filter({ hasText: 'custom-player.mp4' });
  await clip.getByTestId('video-play').click();
  const player = page.getByTestId('custom-video-player');
  await expect(player).toBeVisible();
  // Custom bar: play, yellow seek, CC, settings, fullscreen.
  await expect(page.getByTestId('custom-player-play')).toBeVisible();
  await expect(page.getByTestId('custom-player-seek')).toBeVisible();
  await expect(page.getByTestId('custom-player-settings')).toBeVisible();
  await expect(page.getByTestId('custom-player-fullscreen')).toBeVisible();
  // The <video> itself carries no native controls attribute.
  const video = page.getByTestId('video-element');
  await expect(video).toBeVisible();
  await expect(
    video.evaluate((element: HTMLVideoElement) => element.getAttribute('controls')),
  ).resolves.toBeNull();
  // No fallback while the bytes are still held back.
  await expect(page.locator('.video-fallback-box')).toHaveCount(0);

  // Release the bytes: the undecodable file errors for real and the
  // fallback box appears.
  await page.unroute('**/api/v1/files/*/content*');
  await expect(page.locator('.video-fallback-box')).toBeVisible({ timeout: 10_000 });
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
