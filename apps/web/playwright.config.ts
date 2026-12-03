// SPDX-License-Identifier: AGPL-3.0-or-later
// Browser tests of the built app (`pnpm e2e` builds it first). Each test
// starts its own mock server (e2e/mockServer.ts), so they run in parallel.
import { defineConfig, devices } from '@playwright/test';

export default defineConfig({
  testDir: 'e2e',
  testMatch: '*.e2e.ts',
  forbidOnly: !!process.env['CI'],
  retries: process.env['CI'] ? 1 : 0,
  reporter: process.env['CI'] ? 'line' : 'list',
  use: { trace: 'retain-on-failure' },
  projects: [{ name: 'chromium', use: { ...devices['Desktop Chrome'] } }],
});
