// SPDX-License-Identifier: AGPL-3.0-or-later
// Fake data and a scripted API for the design captures. Everything is made
// up: the banks are the demo "Fake Bank" and an invented savings bank with a
// long name, the household is the Doe family, and no credential, code or
// key ever exists. The browser never reaches a server: Playwright answers
// every request, the built app from `dist-design/` and the API from here.
import type { Page, Route } from '@playwright/test';
import { readFile } from 'node:fs/promises';
import { extname, join, normalize } from 'node:path';
import { fileURLToPath } from 'node:url';
import type { components } from '../../src/api/schema';

type Schemas = components['schemas'];
export type Connection = Schemas['ConnectionDto'];
type Connector = Schemas['ConnectorDto'];
type Application = Schemas['ApplicationDto'];
type Account = Schemas['AccountDto'];
type Transaction = Schemas['TransactionDto'];
type Job = Schemas['SyncJobDto'];

export const ORIGIN = 'http://solde.test';
const DIST = fileURLToPath(new URL('../../dist-design/', import.meta.url));

/** The frozen "now" of every capture. */
export const NOW = new Date('2026-11-20T09:30:00Z');
const DAY = 24 * 60 * 60 * 1000;
const at = (offsetMs: number) =>
  new Date(NOW.getTime() + offsetMs).toISOString();

const id = (n: number) =>
  `00000000-0000-7000-8000-${String(n).padStart(12, '0')}`;

const ME = {
  user: { id: id(1), name: 'Jane Doe', role: 'admin' },
  household: { id: id(2), name: 'Doe family' },
  insecure_cookies: false,
};

export const CONNECTORS: Connector[] = [
  {
    id: 'fake-bank',
    display_name: 'Fake Bank',
    setup_flow: 'fake-bank',
    stability: 'experimental',
    credential_fields: [
      {
        name: 'username',
        label: 'Username',
        kind: 'text',
        required: true,
        constraints: {},
      },
      {
        name: 'password',
        label: 'Password',
        kind: 'secret',
        required: true,
        constraints: {},
      },
    ],
  },
  {
    id: 'demo-savings',
    display_name: 'Sparkasse Musterstadt-Beispielhausen',
    setup_flow: 'generic',
    stability: 'experimental',
    credential_fields: [
      {
        name: 'username',
        label: 'Username',
        kind: 'text',
        required: true,
        constraints: {},
      },
      {
        name: 'pin',
        label: 'PIN',
        kind: 'secret',
        required: true,
        constraints: {},
      },
    ],
  },
  {
    id: 'enable-banking',
    display_name: 'Enable Banking',
    setup_flow: 'enable-banking',
    stability: 'experimental',
    credential_fields: [
      {
        name: 'application_id',
        label: 'Application ID',
        kind: 'text',
        required: true,
        constraints: {},
      },
      {
        name: 'aspsp_name',
        label: 'Bank name',
        kind: 'text',
        required: true,
        constraints: {},
      },
      {
        name: 'aspsp_country',
        label: 'Bank country (ISO 3166-1 alpha-2)',
        kind: 'text',
        required: true,
        constraints: {},
      },
      {
        name: 'private_key',
        label: 'Application private key (PEM)',
        kind: 'signing_key',
        required: true,
        constraints: {},
      },
    ],
  },
];

export const APPLICATIONS: Application[] = [
  {
    id: id(0xa1),
    connector_id: 'enable-banking',
    name: 'Doe household application',
    created_at: at(-40 * DAY),
  },
  {
    id: id(0xa2),
    connector_id: 'enable-banking',
    name: 'Sandbox test',
    created_at: at(-12 * DAY),
  },
];

export const ASPSPS = [
  { name: 'Fake Bank', country: 'FR' },
  { name: 'Banque Exemple', country: 'FR' },
  { name: 'Sparkasse Musterstadt-Beispielhausen', country: 'DE' },
  { name: 'Beispielbank', country: 'DE' },
];

function job(
  n: number,
  connection: string,
  status: Job['status'],
  finishedAgo: number | null,
): Job {
  return {
    id: id(0x500 + n),
    connection_id: connection,
    status,
    trigger: 'scheduled',
    attempts: 1,
    created_at: at(-(finishedAgo ?? 0) - 60_000),
    finished_at: finishedAgo === null ? null : at(-finishedAgo),
  };
}

const schedule = (hours: number, enabled = true) => ({
  interval_seconds: hours * 3600,
  enabled,
  next_run_at: at(hours * 3600 * 1000),
});

/** A healthy direct connection, the base of every other state. */
export function connection(
  n: number,
  overrides: Partial<Connection> = {},
): Connection {
  const connectionId = id(0xc0 + n);
  return {
    id: connectionId,
    connector_id: 'fake-bank',
    source: 'direct',
    schedule: schedule(6),
    active_job: null,
    latest_job: job(n, connectionId, 'succeeded', 2 * 3600 * 1000),
    challenge: null,
    needs_user_action: false,
    proposal: null,
    consent_valid_until: null,
    application_id: null,
    ...overrides,
  };
}

/** Every kind of card the Banks screen draws, at once. */
export function bankList(): Connection[] {
  const syncing = connection(2, {
    connector_id: 'demo-savings',
    schedule: schedule(24),
  });
  syncing.active_job = job(20, syncing.id, 'running', null);
  return [
    connection(1),
    syncing,
    connection(3, {
      connector_id: 'enable-banking',
      application_id: APPLICATIONS[0]?.id,
      schedule: schedule(6, false),
      latest_job: job(3, id(0xc3), 'failed', DAY),
    }),
    connection(4, {
      connector_id: 'enable-banking',
      application_id: APPLICATIONS[0]?.id,
      latest_job: null,
    }),
    connection(5, { source: 'enable_banking', schedule: schedule(168) }),
  ];
}

export function challenge(
  kind: Schemas['ChallengeKindDto'],
): NonNullable<Connection['challenge']> {
  return {
    id: id(0xe1),
    connection_id: id(0xc1),
    kind,
    url: kind === 'redirect' ? 'https://bank.example/consent' : null,
  };
}

export const consentIn = (ms: number) => at(ms);
export { DAY };

const ACCOUNTS: Account[] = [
  {
    id: id(0x101),
    name: 'Joint current account',
    kind: 'checking',
    currency: 'EUR',
    minor_digits: 2,
    balance_minor: 120_000,
    current_balance_minor: 248_035,
    iban: 'FR7600000000000000000000000',
    permission: 'owner',
  },
  {
    id: id(0x102),
    name: 'Savings',
    kind: 'savings',
    currency: 'EUR',
    minor_digits: 2,
    balance_minor: 1_250_000,
    current_balance_minor: 1_250_000,
    iban: null,
    permission: 'owner',
  },
];

const TRANSACTIONS: Transaction[] = [
  {
    id: id(0x201),
    account_id: id(0x101),
    amount_minor: -4_290,
    currency: 'EUR',
    minor_digits: 2,
    label: 'Groceries',
    booking_date: '2026-11-19',
    status: 'booked',
  },
  {
    id: id(0x202),
    account_id: id(0x101),
    amount_minor: 312_040,
    currency: 'EUR',
    minor_digits: 2,
    label: 'Salary',
    booking_date: '2026-11-18',
    status: 'booked',
  },
];

/** What the scripted API answers. `null` lists mean "sync is off". */
export interface Scenario {
  connections?: Connection[] | 'loading' | 'error' | 'unavailable';
  applications?: Application[];
  accounts?: Account[];
  /** How the application bank list answers. */
  aspsps?: 'list' | 'error';
}

export { ACCOUNTS };

/** Serves the app and the scripted API to `page`. */
export async function mockSolde(page: Page, scenario: Scenario) {
  const json = (route: Route, status: number, body?: unknown) =>
    route.fulfill({
      status,
      contentType: 'application/json',
      body: body === undefined ? '' : JSON.stringify(body),
    });
  const connections = scenario.connections ?? bankList();
  await page.route(`${ORIGIN}/**`, async (route) => {
    const url = new URL(route.request().url());
    const method = route.request().method();
    const path = url.pathname;
    if (!path.startsWith('/api/')) {
      const relative = normalize(path === '/' ? 'index.html' : path.slice(1));
      if (relative.startsWith('..')) return route.fulfill({ status: 404 });
      try {
        const body = await readFile(join(DIST, relative));
        const type = {
          '.html': 'text/html; charset=utf-8',
          '.js': 'text/javascript',
          '.css': 'text/css',
          '.woff2': 'font/woff2',
          '.svg': 'image/svg+xml',
        }[extname(relative)];
        return route.fulfill({ status: 200, body, contentType: type });
      } catch {
        return route.fulfill({ status: 404 });
      }
    }
    const api = path.replace(/^\/api\/v1/, '');
    // No live stream: the app falls back to reading the API.
    if (api === '/events') return route.fulfill({ status: 204 });
    if (method === 'GET' && api === '/meta') {
      return json(route, 200, {
        api_version: 1,
        min_client_version: '0.0.0',
        bootstrapped: true,
      });
    }
    if (method === 'GET' && api === '/me') return json(route, 200, ME);
    if (method === 'GET' && api === '/accounts') {
      return json(route, 200, scenario.accounts ?? []);
    }
    const transactions = /^\/accounts\/([^/]+)\/transactions$/.exec(api);
    if (method === 'GET' && transactions) {
      return json(
        route,
        200,
        TRANSACTIONS.filter((t) => t.account_id === transactions[1]),
      );
    }
    if (method === 'GET' && api === '/connectors') {
      return json(route, 200, CONNECTORS);
    }
    if (method === 'GET' && api === '/bank-applications') {
      return json(route, 200, scenario.applications ?? []);
    }
    if (method === 'GET' && api === '/connections') {
      if (connections === 'loading') return; // never answers
      if (connections === 'error') {
        return json(route, 500, { code: 'internal', message: 'internal' });
      }
      if (connections === 'unavailable') {
        return json(route, 503, {
          code: 'sync_unavailable',
          message: 'sync unavailable',
        });
      }
      return json(route, 200, connections);
    }
    const challengeRead = /^\/connections\/([^/]+)\/challenge$/.exec(api);
    if (method === 'GET' && challengeRead && Array.isArray(connections)) {
      const found = connections.find((c) => c.id === challengeRead[1]);
      return found?.challenge
        ? json(route, 200, found.challenge)
        : route.fulfill({ status: 204 });
    }
    if (method === 'POST' && /\/aspsps$/.test(api)) {
      return scenario.aspsps === 'error'
        ? json(route, 502, { code: 'bank_unavailable', message: 'unavailable' })
        : json(route, 200, ASPSPS);
    }
    return json(route, 404, { code: 'not_found', message: 'not found' });
  });
}
