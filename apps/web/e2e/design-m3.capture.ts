// SPDX-License-Identifier: AGPL-3.0-or-later
// The M3 design pass (issue #48): every bank screen and state, captured on
// desktop (1440×900) and mobile (390×844), light and dark, in English and
// in German (pseudo-German text, see `design/pseudo.ts`, with German dates
// and amounts). Run it with `pnpm --dir apps/web design:m3`; it rewrites
// `docs/design/m3/<screen>-<state>-<viewport>-<theme>-<locale>.png`.
//
// It only uses fake data (`design/fixtures.ts`); the API is scripted, so
// no server, bank or credential is involved.
import { expect, test, type Locator, type Page } from '@playwright/test';
import IntlMessageFormat from 'intl-messageformat';
import { mkdir } from 'node:fs/promises';
import { fileURLToPath } from 'node:url';
import english from '../src/i18n/locales/en.json' with { type: 'json' };
import {
  APPLICATIONS,
  ACCOUNTS,
  DAY,
  NOW,
  ORIGIN,
  bankList,
  challenge,
  connection,
  consentIn,
  mockSolde,
  type Scenario,
} from './design/fixtures';
import { pseudoMessage } from './design/pseudo';

const OUT = fileURLToPath(new URL('../../../docs/design/m3/', import.meta.url));

const VIEWPORTS = {
  desktop: { width: 1440, height: 900 },
  mobile: { width: 390, height: 844 },
} as const;
const THEMES = ['light', 'dark'] as const;
const LOCALES = { en: 'en-GB', de: 'de-DE' } as const;
type Locale = keyof typeof LOCALES;

type Tree = { [key: string]: string | Tree };

/** The interface text the app shows for `key` in `locale`. */
function message(
  locale: Locale,
  key: string,
  args: Record<string, string | number> = {},
): string {
  let node: string | Tree = english as unknown as Tree;
  for (const part of key.split('.')) {
    if (typeof node === 'string') break;
    node = node[part] ?? '';
  }
  if (typeof node !== 'string') throw new Error(`No message ${key}`);
  const source = locale === 'de' ? pseudoMessage(node) : node;
  return String(new IntlMessageFormat(source, LOCALES[locale]).format(args));
}

interface Shot {
  screen: string;
  state: string;
  scenario: Scenario;
  route?: string;
  /** The whole page for screens; the window for dialogs over them. */
  fullPage?: boolean;
  /** Brings the page into the state to capture. */
  act?: (
    page: Page,
    t: (key: string, args?: Record<string, string>) => string,
  ) => Promise<void>;
}

const dialog = (page: Page): Locator => page.locator('dialog[open]').last();

async function openMenuItem(
  page: Page,
  t: (key: string, args?: Record<string, string>) => string,
  item: string,
) {
  await page
    .getByRole('button', {
      name: t('connections.moreActions', { bank: 'Fake Bank' }),
    })
    .first()
    .click();
  await page.getByRole('menuitem', { name: t(item) }).click();
  await expect(dialog(page)).toBeVisible();
}

async function openConnect(
  page: Page,
  t: (key: string, args?: Record<string, string>) => string,
) {
  await page
    .getByRole('button', { name: t('connections.add.title') })
    .first()
    .click();
  await expect(dialog(page)).toBeVisible();
}

/** Step one of the dialog: click a bank, and its own flow opens. */
async function chooseBank(page: Page, name: string) {
  await dialog(page).getByRole('button', { name }).click();
}

const SHOTS: Shot[] = [
  // --- The Banks screen -------------------------------------------------
  {
    screen: 'banks',
    state: 'empty',
    scenario: { connections: [] },
    fullPage: true,
  },
  {
    screen: 'banks',
    state: 'loading',
    scenario: { connections: 'loading' },
    fullPage: true,
  },
  {
    screen: 'banks',
    state: 'error',
    scenario: { connections: 'error' },
    fullPage: true,
    act: async (page, t) => {
      await expect(page.getByText(t('common.loadFailed'))).toBeVisible({
        timeout: 15_000,
      });
    },
  },
  {
    screen: 'banks',
    state: 'unavailable',
    scenario: { connections: 'unavailable' },
    fullPage: true,
  },
  {
    screen: 'banks',
    state: 'list',
    scenario: { connections: bankList(), applications: APPLICATIONS },
    fullPage: true,
  },
  {
    screen: 'banks',
    state: 'action-required',
    scenario: {
      connections: [
        connection(1, {
          needs_user_action: true,
          latest_job: {
            ...bankList()[0]!.latest_job!,
            status: 'needs_user_action',
          },
        }),
      ],
    },
    fullPage: true,
  },
  {
    screen: 'banks',
    state: 'proposal-switch',
    scenario: {
      connections: [
        connection(1, {
          proposal: { offer: 'switch', broken_since: consentIn(-2 * DAY) },
        }),
      ],
    },
    fullPage: true,
  },
  {
    screen: 'banks',
    state: 'proposal-set-up',
    scenario: {
      connections: [
        connection(1, {
          proposal: { offer: 'set_up', broken_since: consentIn(-2 * DAY) },
        }),
      ],
    },
    fullPage: true,
  },
  {
    screen: 'banks',
    state: 'consent-renewal',
    scenario: {
      connections: [
        connection(1, { consent_valid_until: consentIn(10 * DAY) }),
        connection(2, {
          connector_id: 'demo-savings',
          consent_valid_until: consentIn(2 * DAY + 3_600_000),
        }),
        connection(3, {
          connector_id: 'enable-banking',
          application_id: APPLICATIONS[0]?.id,
          consent_valid_until: consentIn(6 * 3_600_000),
        }),
      ],
      applications: APPLICATIONS,
    },
    fullPage: true,
  },
  {
    screen: 'banks',
    state: '2fa-waiting',
    scenario: {
      connections: [connection(1, { challenge: challenge('one_time_code') })],
    },
    fullPage: true,
    act: async (page, t) => {
      await expect(dialog(page)).toBeVisible();
      await dialog(page)
        .getByRole('button', { name: t('challenge.later') })
        .click();
      await expect(page.locator('dialog[open]')).toHaveCount(0);
    },
  },
  {
    screen: 'banks',
    state: 'overview-banner',
    route: '#/',
    scenario: {
      connections: [connection(1, { needs_user_action: true })],
      accounts: ACCOUNTS,
    },
    fullPage: true,
  },

  // --- The 2FA dialog ---------------------------------------------------
  ...(['one_time_code', 'app_approval', 'redirect'] as const).map(
    (kind): Shot => ({
      screen: 'challenge',
      state: kind.replaceAll('_', '-'),
      scenario: {
        connections: [connection(1, { challenge: challenge(kind) })],
      },
      act: async (page) => {
        await expect(dialog(page)).toBeVisible();
      },
    }),
  ),
  {
    screen: 'challenge',
    state: 'code-missing',
    scenario: {
      connections: [connection(1, { challenge: challenge('one_time_code') })],
    },
    act: async (page, t) => {
      await expect(dialog(page)).toBeVisible();
      await dialog(page)
        .getByRole('button', { name: t('challenge.send') })
        .click();
      await expect(
        dialog(page).getByText(t('challenge.errors.codeRequired')),
      ).toBeVisible();
    },
  },

  // --- Connect a bank ---------------------------------------------------
  {
    screen: 'connect',
    state: 'direct',
    scenario: {},
    act: async (page, t) => {
      await openConnect(page, t);
      await chooseBank(page, 'Fake Bank');
    },
  },
  {
    screen: 'connect',
    state: 'direct-errors',
    scenario: {},
    act: async (page, t) => {
      await openConnect(page, t);
      await chooseBank(page, 'Fake Bank');
      await dialog(page)
        .getByRole('button', { name: t('connections.add.submit') })
        .click();
      await expect(
        dialog(page).getByText(t('connections.add.fieldRequired')).first(),
      ).toBeVisible();
    },
  },
  {
    screen: 'connect',
    state: 'enable-banking-new',
    scenario: { connections: [] },
    act: async (page, t) => {
      await openConnect(page, t);
      await chooseBank(page, 'Enable Banking');
      await expect(
        dialog(page).getByRole('button', {
          name: t('connections.add.chooseKey'),
        }),
      ).toBeVisible();
    },
  },
  {
    screen: 'connect',
    state: 'enable-banking-banks',
    scenario: { applications: APPLICATIONS },
    act: async (page, t) => {
      await openConnect(page, t);
      await chooseBank(page, 'Enable Banking');
      const country = dialog(page).locator('select').nth(1);
      await expect(country).toBeVisible();
      await country.selectOption('DE');
    },
  },
  {
    screen: 'connect',
    state: 'enable-banking-banks-failed',
    scenario: { applications: APPLICATIONS, aspsps: 'error' },
    act: async (page, t) => {
      await openConnect(page, t);
      await chooseBank(page, 'Enable Banking');
      await expect(
        dialog(page).getByText(t('connections.add.banksFailed')),
      ).toBeVisible();
    },
  },

  // --- A bank's settings and disconnecting it ----------------------------
  {
    screen: 'settings',
    state: 'direct',
    scenario: { connections: [connection(1)] },
    act: (page, t) => openMenuItem(page, t, 'connections.settings.open'),
  },
  {
    screen: 'disconnect',
    state: 'confirm',
    scenario: { connections: [connection(1)] },
    act: (page, t) => openMenuItem(page, t, 'connections.disconnect'),
  },

  // --- Bank applications --------------------------------------------------
  {
    screen: 'applications',
    state: 'list',
    scenario: { connections: bankList(), applications: APPLICATIONS },
    act: async (page, t) => {
      await page
        .getByRole('button', { name: t('connections.applications.open') })
        .click();
      await expect(dialog(page)).toBeVisible();
    },
  },
  {
    screen: 'applications',
    state: 'rotate',
    scenario: { connections: bankList(), applications: APPLICATIONS },
    act: async (page, t) => {
      await page
        .getByRole('button', { name: t('connections.applications.open') })
        .click();
      await dialog(page)
        .getByRole('button', { name: t('connections.applications.rotate') })
        .first()
        .click();
    },
  },
  {
    screen: 'applications',
    state: 'delete',
    scenario: { connections: bankList(), applications: APPLICATIONS },
    act: async (page, t) => {
      await page
        .getByRole('button', { name: t('connections.applications.open') })
        .click();
      await dialog(page)
        .getByRole('button', { name: t('connections.applications.delete') })
        .last()
        .click();
    },
  },
];

for (const [viewport, size] of Object.entries(VIEWPORTS)) {
  for (const theme of THEMES) {
    for (const locale of Object.keys(LOCALES) as Locale[]) {
      test.describe(`${viewport} ${theme} ${locale}`, () => {
        test.use({
          viewport: size,
          colorScheme: theme,
          locale: LOCALES[locale],
          timezoneId: 'Europe/Paris',
          // Phones are touch devices: no hover states.
          hasTouch: viewport === 'mobile',
          isMobile: viewport === 'mobile',
          deviceScaleFactor: 1,
        });

        for (const shot of SHOTS) {
          const name = `${shot.screen}-${shot.state}-${viewport}-${theme}-${locale}`;
          test(name, async ({ page }) => {
            await page.clock.setFixedTime(NOW);
            await mockSolde(page, shot.scenario);
            const t = (key: string, args?: Record<string, string>) =>
              message(locale, key, args);
            await page.goto(`${ORIGIN}/${shot.route ?? '#/connections'}`);
            await expect(page.locator('main')).toBeVisible();
            await expect(
              page.getByRole('heading', { level: 1 }).first(),
            ).toBeVisible();
            if (shot.act) await shot.act(page, t);
            else if (shot.scenario.connections !== 'loading') {
              await expect(page.getByText(t('common.loading'))).toHaveCount(0);
            }
            await page.evaluate(() => document.fonts.ready);
            // No hover left on the last button clicked.
            await page.mouse.move(0, 0);
            if (shot.fullPage) {
              // Grow the window to the page instead of a full-page shot:
              // fixed bars (the tab bar) then sit at the bottom, as on a
              // phone scrolled to the end, not in the middle of the page.
              const height = await page.evaluate(
                () => document.documentElement.scrollHeight,
              );
              await page.setViewportSize({
                width: size.width,
                height: Math.max(size.height, height),
              });
            }
            await mkdir(OUT, { recursive: true });
            await page.screenshot({
              path: `${OUT}${name}.png`,
              animations: 'disabled',
            });
          });
        }
      });
    }
  }
}
