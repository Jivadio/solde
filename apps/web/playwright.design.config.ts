// SPDX-License-Identifier: AGPL-3.0-or-later
// The design captures (`pnpm design:m3`): screenshots of the bank screens
// for the M3 design pass, written to `docs/design/m3/`. Kept apart from the
// browser tests (`playwright.config.ts`): they check nothing new and write
// files, so CI does not run them.
import { defineConfig, devices } from '@playwright/test';

export default defineConfig({
  testDir: 'e2e',
  testMatch: 'design-m3.capture.ts',
  fullyParallel: true,
  reporter: 'line',
  projects: [{ name: 'chromium', use: { ...devices['Desktop Chrome'] } }],
});
