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

/** Register a fresh user via the API. Returns the credentials. */
export async function registerViaApi(
  request: APIRequestContext,
  prefix = 'e2e',
): Promise<TestUser> {
  const email = uniqueEmail(prefix);
  const password = TEST_PASSWORD;
  const response = await request.post('/v1/auth/register', {
    data: { email, password, display_name: 'E2E User' },
  });
  expect(response.ok(), `register failed: ${response.status()} ${await response.text()}`).toBeTruthy();
  return { email, password };
}

/** Log in via the API (sets the session cookie on this context). */
export async function loginViaApi(
  request: APIRequestContext,
  user: TestUser,
): Promise<void> {
  const response = await request.post('/v1/auth/login', {
    data: { email: user.email, password: user.password },
  });
  expect(response.ok(), `login failed: ${response.status()} ${await response.text()}`).toBeTruthy();
}

export interface UploadedFile {
  id: string;
  name: string;
}

/** Small-file multipart upload via the API. Returns the file id. */
export async function uploadViaApi(
  request: APIRequestContext,
  name: string,
  content: Buffer,
  mimeType = 'text/plain',
): Promise<UploadedFile> {
  const response = await request.post('/v1/files', {
    multipart: {
      file: { name, mimeType, buffer: content },
    },
  });
  expect(response.ok(), `upload failed: ${response.status()} ${await response.text()}`).toBeTruthy();
  const body = (await response.json()) as { id: string; name: string };
  return { id: body.id, name: body.name };
}

/** Create a share link via the API. Returns the token and the link id. */
export async function createShareViaApi(
  request: APIRequestContext,
  fileId: string,
  role = 'viewer',
  extra: Record<string, unknown> = {},
): Promise<{ token: string; id: string }> {
  const response = await request.post('/v1/shares', {
    data: { file_id: fileId, role, hide_download: false, ...extra },
  });
  expect(response.ok(), `share failed: ${response.status()} ${await response.text()}`).toBeTruthy();
  const body = (await response.json()) as { token: string; id: string };
  return { token: body.token, id: body.id };
}

/** List the current user's files via the API (first page). */
export async function listFilesViaApi(
  request: APIRequestContext,
  category?: string,
): Promise<Array<{ id: string; name: string; category?: string }>> {
  const query = category ? `?category=${encodeURIComponent(category)}` : '';
  const response = await request.get(`/v1/files${query}`);
  expect(response.ok()).toBeTruthy();
  const body = (await response.json()) as { items: Array<{ id: string; name: string; category?: string }> };
  return body.items;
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
