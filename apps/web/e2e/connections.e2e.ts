// SPDX-License-Identifier: AGPL-3.0-or-later
// The 2FA scenarios of issue #46 in a real browser: the dialog opens in
// under two seconds over SSE, works with the stream refused or buffered
// (polling fallback), and an unanswered challenge ends in "action
// required", from which a new sync starts again.
import { expect, test, type Page } from '@playwright/test';
import { MockSolde, type MockOptions } from './mockServer';

async function open(page: Page, options: MockOptions) {
  const mock = new MockSolde(options);
  const url = await mock.start();
  await page.goto(`${url}#/connections`);
  await expect(page.getByRole('region', { name: 'Fake Bank' })).toBeVisible();
  return mock;
}

const dialog = (page: Page) =>
  page.getByRole('dialog', { name: 'Fake Bank asks for a security check' });

async function answer(page: Page, mock: MockSolde) {
  await dialog(page).getByLabel('Code').fill('123456');
  await dialog(page).getByRole('button', { name: 'Send' }).click();
  await expect(dialog(page)).toBeHidden();
  await expect(
    page.getByText('Sent to Fake Bank. The sync goes on.'),
  ).toBeVisible();
  expect(mock.answers).toEqual(['123456']);
  await expect(page.getByText(/^Last synced on/)).toBeVisible({
    timeout: 10_000,
  });
}

let mock: MockSolde | undefined;
test.afterEach(async () => {
  await mock?.stop();
  mock = undefined;
});

test('opens the 2FA dialog in under two seconds over SSE', async ({ page }) => {
  mock = await open(page, { stream: 'live' });
  await page.getByRole('button', { name: 'Sync now' }).click();
  await expect(dialog(page)).toBeVisible({ timeout: 2_000 });
  expect(Date.now() - mock.challengeRaisedAt).toBeLessThan(2_000);
  await expect(dialog(page).getByLabel('Code')).toBeFocused();
  const readsBefore = mock.reads;
  await answer(page, mock);
  // Live events: no polling was needed.
  expect(mock.reads - readsBefore).toBeLessThan(4);
});

for (const stream of ['refused', 'buffered'] as const) {
  test(`falls back to polling when the stream is ${stream}`, async ({
    page,
  }) => {
    mock = await open(page, { stream });
    await page.getByRole('button', { name: 'Sync now' }).click();
    // No event within five seconds, then a read every two seconds.
    await expect(dialog(page)).toBeVisible({ timeout: 9_000 });
    await answer(page, mock);
  });
}

test('works when the browser blocks the stream', async ({ page }) => {
  await page.route('**/api/v1/events', (route) => route.abort());
  mock = await open(page, { stream: 'live' });
  await page.getByRole('button', { name: 'Sync now' }).click();
  await expect(dialog(page)).toBeVisible({ timeout: 9_000 });
  await answer(page, mock);
});

test('an unanswered challenge times out into "action required"', async ({
  page,
}) => {
  // A real server waits five minutes; the mock waits two seconds.
  mock = await open(page, { stream: 'live', challengeTimeoutMs: 2_000 });
  await page.getByRole('button', { name: 'Sync now' }).click();
  await expect(dialog(page)).toBeVisible({ timeout: 2_000 });
  await expect(dialog(page)).toBeHidden({ timeout: 5_000 });
  const card = page.getByRole('region', { name: 'Fake Bank' });
  await expect(card.getByText('Fake Bank needs you')).toBeVisible();
  await expect(card.getByText('Action required')).toBeVisible();

  // Elsewhere in the app, the shell's banner leads back here.
  await page.getByRole('link', { name: 'Overview' }).first().click();
  await page.getByRole('link', { name: 'Open Banks' }).click();

  // Syncing again resumes the job and asks again.
  await page.getByRole('button', { name: 'Sync now' }).click();
  await expect(dialog(page)).toBeVisible({ timeout: 2_000 });
  await expect(card.getByText('Fake Bank needs you')).toBeHidden();
});

test('the same timeout is noticed without the stream', async ({ page }) => {
  mock = await open(page, { stream: 'refused', challengeTimeoutMs: 8_000 });
  await page.getByRole('button', { name: 'Sync now' }).click();
  await expect(dialog(page)).toBeVisible({ timeout: 9_000 });
  await expect(dialog(page)).toBeHidden({ timeout: 10_000 });
  await expect(page.getByText('Fake Bank needs you')).toBeVisible();
});

test('proposes Enable Banking and lets the member dismiss it', async ({
  page,
}) => {
  mock = await open(page, { proposal: 'set_up' });
  const card = page.getByRole('region', { name: 'Fake Bank' });
  await expect(
    card.getByText('Fake Bank’s direct connection is broken'),
  ).toBeVisible();
  await card.getByRole('button', { name: 'Connect Enable Banking' }).click();
  const add = page.getByRole('dialog', { name: 'Connect a bank' });
  // Opened on Enable Banking's own flow: the banner chose the bank already.
  await expect(add.getByLabel('Application ID')).toBeVisible();
  await add.getByRole('button', { name: 'Cancel' }).click();
  await card.getByRole('button', { name: 'Not now' }).click();
  await expect(
    card.getByText('Fake Bank’s direct connection is broken'),
  ).toBeHidden();
});
