// Shared API helpers for the e2e specs.
//
// The helpers use `page.request` (same browser context as the page) so
// the session cookie set by register/login is shared with the UI.
// Endpoint shapes are the doc 03 §5 contract as implemented by
// Streams 2–6; if a shape differs, these helpers fail loudly and the
// specs that depend on them fail too — that is the point of the suite.
import { expect, type APIRequestContext } from '@playwright/test';

export const TEST_PASSWORD = 'Test-password-1';

/** A unique email per test, so serial tests never collide. */
export function uniqueEmail(prefix: string): string {
  const stamp = `${Date.now()}-${Math.floor(Math.random() * 1_000_000)}`;
  return `${prefix}-${stamp}@example.test`;
}

export interface TestUser {
  email: string;
  password: string;
}

/** Register a fresh user via the API. Returns the credentials.
 * Sends the CSRF token when this context already holds one (a
 * second register in one context would otherwise be a
 * cookie-authenticated mutation without a token). */
export async function registerViaApi(
  request: APIRequestContext,
  prefix = 'e2e',
): Promise<TestUser> {
  const email = uniqueEmail(prefix);
  const password = TEST_PASSWORD;
  const response = await request.post('/api/v1/auth/register', {
    headers: await csrfHeaders(request),
    data: { email, password, display_name: 'E2E User' },
  });
  expect(response.ok(), `register failed: ${response.status()} ${await response.text()}`).toBeTruthy();
  return { email, password };
}

/** Log in via the API (sets the session cookie on this context).
 * Sends the CSRF token when this context already holds one — e.g.
 * right after `registerViaApi`, the register response set a session
 * cookie, so a bare login would be a cookie-authenticated mutation
 * without a token (403 `csrf_failed`); the frontend fetch layer
 * sends the token on login the same way. */
export async function loginViaApi(
  request: APIRequestContext,
  user: TestUser,
): Promise<void> {
  const response = await request.post('/api/v1/auth/login', {
    headers: await csrfHeaders(request),
    data: { email: user.email, password: user.password },
  });
  expect(response.ok(), `login failed: ${response.status()} ${await response.text()}`).toBeTruthy();
}

export interface UploadedFile {
  id: string;
  name: string;
}

/** CSRF cookie/header names (must match `CSRF_COOKIE_NAME` /
 * `CSRF_HEADER_NAME` in `crates/core/src/config.rs`). */
const CSRF_COOKIE_NAME = 'open_drive_csrf';
const CSRF_HEADER_NAME = 'X-CSRF-Token';

/** Read the CSRF token the server set at login/register from this
 * request context's cookies (Phase 1, item 1.9: cookie-authenticated
 * mutations must send `X-CSRF-Token` matching the `open_drive_csrf`
 * cookie). Returns `{}` when no token is present — unauthenticated
 * calls, which need no token. */
export async function csrfHeaders(
  request: APIRequestContext,
): Promise<Record<string, string>> {
  const state = await request.storageState();
  const token = state.cookies.find((c) => c.name === CSRF_COOKIE_NAME)?.value;
  return token ? { [CSRF_HEADER_NAME]: token } : {};
}

/** Small-file multipart upload via the API. Returns the file id. */
export async function uploadViaApi(
  request: APIRequestContext,
  name: string,
  content: Buffer,
  mimeType = 'text/plain',
): Promise<UploadedFile> {
  const response = await request.post('/api/v1/files', {
    headers: await csrfHeaders(request),
    multipart: {
      file: { name, mimeType, buffer: content },
    },
  });
  expect(response.ok(), `upload failed: ${response.status()} ${await response.text()}`).toBeTruthy();
  const body = (await response.json()) as { data: { id: string; name: string } };
  return { id: body.data.id, name: body.data.name };
}

/** Create a share link via the API. Returns the token and the link id. */
export async function createShareViaApi(
  request: APIRequestContext,
  fileId: string,
  role = 'viewer',
  extra: Record<string, unknown> = {},
): Promise<{ token: string; id: string }> {
  const response = await request.post('/api/v1/shares', {
    headers: await csrfHeaders(request),
    data: { file_id: fileId, role, hide_download: false, ...extra },
  });
  expect(response.ok(), `share failed: ${response.status()} ${await response.text()}`).toBeTruthy();
  const body = (await response.json()) as { data: { token: string; id: string } };
  return { token: body.data.token, id: body.data.id };
}

/** List the current user's files via the API (first page). */
export async function listFilesViaApi(
  request: APIRequestContext,
  category?: string,
): Promise<Array<{ id: string; name: string; category?: string }>> {
  const query = category ? `?category=${encodeURIComponent(category)}` : '';
  const response = await request.get(`/api/v1/nodes${query}`);
  expect(response.ok()).toBeTruthy();
  const body = (await response.json()) as {
    data: Array<{ id: string; name: string; category?: string }>;
  };
  return body.data;
}

/** A 1x1 transparent PNG (valid image bytes for the gallery). */
export function tinyPng(): Buffer {
  return Buffer.from(
    'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==',
    'base64',
  );
}

/** A valid PCM WAV of `seconds` of silence (44.1 kHz, 16-bit, mono). */
export function silenceWav(seconds: number): Buffer {
  const sampleRate = 44_100;
  const samples = sampleRate * seconds;
  const dataSize = samples * 2;
  const header = Buffer.alloc(44);
  header.write('RIFF', 0);
  header.writeUInt32LE(36 + dataSize, 4);
  header.write('WAVE', 8);
  header.write('fmt ', 12);
  header.writeUInt32LE(16, 16);
  header.writeUInt16LE(1, 20);
  header.writeUInt16LE(1, 22);
  header.writeUInt32LE(sampleRate, 24);
  header.writeUInt32LE(sampleRate * 2, 28);
  header.writeUInt16LE(2, 32);
  header.writeUInt16LE(16, 34);
  header.write('data', 36);
  header.writeUInt32LE(dataSize, 40);
  return Buffer.concat([header, Buffer.alloc(dataSize)]);
}

/** A minimal MP4: an `ftyp` box only (valid container bytes, no
 * decodable frames — browsers cannot play it, so the download
 * fallback is expected). */
export function tinyMp4(): Buffer {
  return Buffer.from([
    0x00, 0x00, 0x00, 0x18, 0x66, 0x74, 0x79, 0x70, 0x69, 0x73, 0x6f, 0x6d,
    0x00, 0x00, 0x00, 0x00, 0x69, 0x73, 0x6f, 0x6d, 0x69, 0x73, 0x6f, 0x32,
  ]);
}

/** A minimal MIDI file (browsers cannot decode it: the download fallback). */
export function tinyMidi(): Buffer {
  return Buffer.from([
    0x4d, 0x54, 0x68, 0x64, 0x00, 0x00, 0x00, 0x06, 0x00, 0x00, 0x00, 0x01, 0x00, 0x60,
    0x4d, 0x54, 0x72, 0x6b, 0x00, 0x00, 0x00, 0x04, 0x00, 0xff, 0x2f, 0x00,
  ]);
}
