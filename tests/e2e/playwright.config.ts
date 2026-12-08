import { defineConfig } from '@playwright/test';

// Playwright config for Open Drive e2e tests (Stream 7).
// The server under test is started by the CI e2e job (see
// .github/workflows/ci.yml) on a temp data dir + temp port, serving the
// built frontend from the same origin. The base URL comes from the
// environment and is never hardcoded in a spec:
//   E2E_BASE_URL=http://127.0.0.1:3000  (default when unset)
// Tests are serial (workers: 1): several specs share one server and one
// user namespace, and parallel workers would race on the same file
// names. Each test creates its own user with a unique email.
export default defineConfig({
  testDir: '.',
  timeout: 60_000,
  expect: {
    timeout: 10_000,
  },
  retries: 0,
  workers: 1,
  reporter: [['list']],
  use: {
    baseURL: process.env.E2E_BASE_URL ?? 'http://127.0.0.1:3000',
    trace: 'on-first-retry',
  },
});
