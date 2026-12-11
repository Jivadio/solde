// SPDX-License-Identifier: AGPL-3.0-or-later
// An in-memory stand-in for the Solde API, installed as `fetch`. It keeps
// just enough state for flow tests and records every request.
import { vi } from 'vitest';
import type {
  Access,
  Account,
  ApiToken,
  Application,
  Budget,
  Category,
  Connection,
  Connector,
  Invitation,
  Me,
  Rule,
  Transaction,
  User,
} from '../api/client';

export interface RecordedRequest {
  method: string;
  path: string;
  /** The query string, without `?`. */
  query: string;
  contentType: string | null;
  body: unknown;
}

interface Member {
  user: User;
  email: string;
  password: string;
}

export interface FakeState {
  bootstrapped: boolean;
  /** The one-time code `/setup` requires. */
  setupCode: string;
  household: { id: string; name: string };
  members: Member[];
  /** Id of the signed-in member, or null. */
  session: string | null;
  accounts: Account[];
  access: Record<string, Access[]>;
  transactions: Record<string, Transaction[]>;
  /** Household (owner_user_id null) and personal categories. */
  categories: Category[];
  /** Categorization rules the signed-in member manages. */
  rules: Rule[];
  /** Monthly budgets of the signed-in member. */
  budgets: Budget[];
  invitations: Invitation[];
  /** Invitation tokens that `/invitations/accept` takes (once each). */
  inviteTokens: string[];
  tokens: ApiToken[];
  /** When set, `/auth/logout` fails with a 500 (session left open). */
  failLogout?: boolean;
  /** The server runs with `SOLDE_INSECURE_COOKIES=1`. */
  insecureCookies?: boolean;
  /** The server runs without the sync engine (`503 sync_unavailable`). */
  syncUnavailable?: boolean;
  /** `POST /connections/{id}/sync` fails with a 500 (to test a failed start). */
  failSync?: boolean;
  /** `POST /connections` fails with a 500 (the bank was never reached). */
  failConnections?: boolean;
  /** The challenge answer is refused with a 422 (a wrong or expired code). */
  rejectAnswer?: boolean;
  connectors: Connector[];
  /** The signed-in member's bank connections. */
  connections: Connection[];
  /** The signed-in member's bank applications. */
  applications: Application[];
  /** Credentials received by `POST /connections`, for assertions. */
  credentials: string[];
  /** Application credentials received by `POST /bank-applications`. */
  applicationCredentials: string[];
  /** Answers received by `POST /challenges/{id}/answer`. */
  answers: string[];
}

/** A declared credential field: required, with no length bound. */
function declared(
  name: string,
  label: string,
  kind: Connector['credential_fields'][number]['kind'],
): Connector['credential_fields'][number] {
  return { name, label, kind, required: true, constraints: {} };
}

export const FAKE_BANK: Connector = {
  id: 'fake-bank',
  display_name: 'Fake Bank',
  setup_flow: 'fake-bank',
  stability: 'experimental',
  credential_fields: [
    declared('username', 'Username', 'text'),
    declared('password', 'Password', 'secret'),
  ],
};

export const ENABLE_BANKING_CONNECTOR: Connector = {
  id: 'enable-banking',
  display_name: 'Enable Banking',
  setup_flow: 'enable-banking',
  stability: 'experimental',
  credential_fields: [
    // The connector's own English labels: the form shows the translated
    // ones ("Application ID", "Private key").
    declared('application_id', 'Enable Banking application id', 'text'),
    declared('aspsp_name', 'Bank name', 'text'),
    declared('aspsp_country', 'Bank country (ISO 3166-1 alpha-2)', 'text'),
    declared('private_key', 'Application private key (PEM)', 'signing_key'),
  ],
};

/** Trade Republic's declared fields; its flow adds the country choice. */
export const TRADE_REPUBLIC: Connector = {
  id: 'trade-republic',
  display_name: 'Trade Republic',
  setup_flow: 'trade-republic',
  stability: 'experimental',
  credential_fields: [
    declared('phone', 'Phone number', 'text'),
    declared('pin', 'PIN', 'secret'),
  ],
};

/**
 * La Banque Postale's declared field: the identifier alone. Its six-digit code
 * is asked on the bank's keypad during the first sync, inside the same setup
 * dialog.
 */
export const BANQUE_POSTALE: Connector = {
  id: 'banque-postale',
  display_name: 'La Banque Postale',
  setup_flow: 'banque-postale',
  stability: 'experimental',
  credential_fields: [declared('username', 'Customer identifier', 'text')],
};

/** What the fake Enable Banking application can connect. */
export const ASPSPS = [
  { name: 'Fake National Bank', country: 'FR' },
  { name: 'Fake Regional Bank', country: 'FR' },
  { name: 'Fake German Bank', country: 'DE' },
];

/** A synced Fake Bank connection with nothing pending. */
export function fakeConnection(
  overrides: Partial<Connection> = {},
): Connection {
  return {
    id: '00000000-0000-7000-8000-0000000000c1',
    connector_id: 'fake-bank',
    application_id: null,
    source: 'direct',
    schedule: {
      interval_seconds: 21600,
      enabled: true,
      next_run_at: '2026-11-10T16:00:00.000000Z',
    },
    active_job: null,
    latest_job: {
      id: '00000000-0000-7000-8000-0000000000j0',
      connection_id: '00000000-0000-7000-8000-0000000000c1',
      status: 'succeeded',
      trigger: 'scheduled',
      attempts: 1,
      created_at: '2026-11-10T10:00:00.000000Z',
      finished_at: '2026-11-10T10:00:05.000000Z',
    },
    challenge: null,
    needs_user_action: false,
    proposal: null,
    consent_valid_until: null,
    ...overrides,
  };
}

export const JANE: Member = {
  user: {
    id: '00000000-0000-7000-8000-000000000001',
    name: 'Jane Doe',
    role: 'admin',
  },
  email: 'jane@example.com',
  password: 'correct horse battery',
};

export const JOHN: Member = {
  user: {
    id: '00000000-0000-7000-8000-000000000002',
    name: 'John Doe',
    role: 'member',
  },
  email: 'john@example.com',
  password: 'another long password',
};

/** Fake setup code, as the server prints it in its log. */
export const SETUP_CODE = 'ABCD-EFGH-JKMN-PQRS';

/** ISO 4217 minor-unit digits of the currencies the tests use. */
const MINOR_DIGITS: Record<string, number> = { EUR: 2, HUF: 2, IQD: 3, JPY: 0 };

export function emptyState(): FakeState {
  return {
    bootstrapped: false,
    setupCode: SETUP_CODE,
    household: { id: '00000000-0000-7000-8000-0000000000aa', name: '' },
    members: [],
    session: null,
    accounts: [],
    access: {},
    transactions: {},
    categories: [
      {
        id: '00000000-0000-7000-8000-0000000000c1',
        scope: 'household',
        owner_user_id: null,
        key: 'groceries',
        name: 'Groceries',
        kind: 'expense',
        color: 'pine',
        archived: false,
      },
      {
        id: '00000000-0000-7000-8000-0000000000c2',
        scope: 'household',
        owner_user_id: null,
        key: 'salary',
        name: 'Salary',
        kind: 'income',
        color: 'teal',
        archived: false,
      },
    ],
    rules: [],
    budgets: [],
    invitations: [],
    inviteTokens: [],
    tokens: [],
    connectors: [FAKE_BANK, ENABLE_BANKING_CONNECTOR],
    connections: [],
    applications: [],
    credentials: [],
    applicationCredentials: [],
    answers: [],
  };
}

/** A set-up household with Jane (admin) and John (member). */
export function householdState(overrides: Partial<FakeState> = {}): FakeState {
  return {
    ...emptyState(),
    bootstrapped: true,
    household: {
      id: '00000000-0000-7000-8000-0000000000aa',
      name: 'Doe family',
    },
    members: [JANE, JOHN],
    ...overrides,
  };
}

function json(status: number, body?: unknown): Response {
  return new Response(body === undefined ? null : JSON.stringify(body), {
    status,
    headers: body === undefined ? {} : { 'Content-Type': 'application/json' },
  });
}

const error = (status: number, code: string) =>
  json(status, { code, message: 'fixed english message' });

// Generated ids use their own block (`9000`), so they never collide with
// the fixture ids (`8000`) above or in the tests.
let counter = 0;
const newId = () =>
  `00000000-0000-7000-9000-${String(++counter).padStart(12, '0')}`;

export function installFakeApi(state: FakeState) {
  const requests: RecordedRequest[] = [];

  const me = (): Me | null => {
    const member = state.members.find((m) => m.user.id === state.session);
    return member
      ? {
          user: member.user,
          household: state.household,
          insecure_cookies: state.insecureCookies ?? false,
        }
      : null;
  };

  const visible = (accountId: string) => {
    const entry = state.access[accountId]?.find(
      (a) => a.user_id === state.session,
    );
    const account = state.accounts.find((a) => a.id === accountId);
    if (!account || !entry) return null;
    // Opening balance plus booked transactions in the account's currency,
    // exact (bigint), and null when the total is not a safe integer: like
    // the server.
    const booked = (state.transactions[accountId] ?? [])
      .filter(
        (tx) => tx.status === 'booked' && tx.currency === account.currency,
      )
      .reduce((sum, tx) => sum + BigInt(tx.amount_minor), 0n);
    const total =
      account.balance_minor == null
        ? null
        : BigInt(account.balance_minor) + booked;
    const max = BigInt(Number.MAX_SAFE_INTEGER);
    return {
      ...account,
      permission: entry.permission,
      current_balance_minor:
        total == null || total > max || total < -max ? null : Number(total),
    };
  };

  const budgetRows = (
    budget: Budget,
    year: number,
    month: number,
  ): Transaction[] => {
    const prefix = `${year}-${String(month).padStart(2, '0')}`;
    return Object.entries(state.transactions)
      .filter(([accountId]) =>
        state.access[accountId]?.some(
          (entry) => entry.user_id === state.session,
        ),
      )
      .flatMap(([, rows]) => rows)
      .filter(
        (tx) =>
          tx.category?.id === budget.category.id &&
          tx.currency === budget.currency &&
          tx.status === 'booked' &&
          tx.amount_minor < 0 &&
          tx.booking_date.startsWith(prefix),
      );
  };

  /** One cursor page: rows after the cursor's own row, at most `limit`. */
  const paginate = (
    rows: Transaction[],
    limit: number,
    cursor: string | null,
    token: string,
  ): { page: Transaction[]; next: string | null } => {
    let rest = rows;
    if (cursor) {
      const id = cursor.split('.')[1];
      const index = rows.findIndex((row) => row.id === id);
      rest = index < 0 ? [] : rows.slice(index + 1);
    }
    const page = rest.slice(0, limit);
    const last = page.at(-1);
    return {
      page,
      next:
        last && rest.length > page.length
          ? `${Date.parse(last.booking_date) / 86_400_000}.${last.id}.${token}`
          : null,
    };
  };

  /** Like the API, a cursor only works with the listing that made it. */
  const cursorMatches = (cursor: string | null, token: string) =>
    cursor === null || cursor.split('.')[2] === token;

  const budgetView = (budget: Budget, year: number, month: number): Budget => {
    const spent = budgetRows(budget, year, month).reduce(
      (sum, tx) => sum - BigInt(tx.amount_minor),
      0n,
    );
    const minor = Number(spent);
    return {
      ...budget,
      year,
      month,
      spent_minor: minor,
      remaining_minor: budget.limit_minor - minor,
    };
  };

  async function handle(request: Request): Promise<Response> {
    const url = new URL(request.url);
    const path = url.pathname.replace(/^\/api\/v1/, '');
    const method = request.method;
    const text = await request.text();
    const body: unknown = text ? JSON.parse(text) : undefined;
    requests.push({
      method,
      path,
      query: url.search.replace(/^\?/, ''),
      contentType: request.headers.get('Content-Type'),
      body,
    });
    if (
      !['GET', 'HEAD'].includes(method) &&
      request.headers.get('Content-Type') !== 'application/json'
    ) {
      return error(415, 'json_required');
    }
    const b = (body ?? {}) as Record<string, unknown>;

    if (method === 'GET' && path === '/meta') {
      return json(200, {
        api_version: 1,
        min_client_version: '0.0.0',
        bootstrapped: state.bootstrapped,
      });
    }
    if (method === 'POST' && path === '/setup') {
      if (state.bootstrapped) return error(409, 'already_bootstrapped');
      if (b.setup_code !== state.setupCode) {
        return error(401, 'invalid_setup_code');
      }
      const member: Member = {
        user: { id: JANE.user.id, name: String(b.name), role: 'admin' },
        email: String(b.email),
        password: String(b.password),
      };
      state.bootstrapped = true;
      state.household = { ...state.household, name: String(b.household_name) };
      state.members.push(member);
      state.session = member.user.id;
      return json(201, me());
    }
    if (method === 'POST' && path === '/auth/login') {
      const member = state.members.find(
        (m) => m.email === b.email && m.password === b.password,
      );
      if (!member) return error(401, 'invalid_credentials');
      state.session = member.user.id;
      return json(200, me());
    }

    if (method === 'POST' && path === '/invitations/accept') {
      const token = String(b.token);
      if (!state.inviteTokens.includes(token)) return error(404, 'not_found');
      state.inviteTokens = state.inviteTokens.filter((t) => t !== token);
      const member: Member = {
        user: { id: newId(), name: String(b.name), role: 'member' },
        email: String(b.email),
        password: String(b.password),
      };
      state.members.push(member);
      state.session = member.user.id;
      return json(201, me());
    }

    const current = me();
    if (!current) return error(401, 'unauthorized');

    if (method === 'POST' && path === '/auth/logout') {
      if (state.failLogout) return error(500, 'internal');
      state.session = null;
      return json(204);
    }
    if (method === 'GET' && path === '/me') return json(200, current);
    if (method === 'GET' && path === '/users') {
      return json(
        200,
        state.members.map((m) => m.user),
      );
    }
    if (method === 'GET' && path === '/accounts') {
      return json(
        200,
        state.accounts.map((a) => visible(a.id)).filter(Boolean),
      );
    }
    if (method === 'GET' && path === '/categories') {
      return json(
        200,
        state.categories.filter(
          (category) =>
            !category.archived &&
            (category.scope === 'household' ||
              category.owner_user_id === current.user.id),
        ),
      );
    }
    if (method === 'GET' && path === '/categories/manage') {
      if (current.user.role !== 'admin') return error(403, 'forbidden');
      return json(
        200,
        state.categories.filter(
          (category) =>
            category.scope === 'household' ||
            category.owner_user_id === current.user.id,
        ),
      );
    }
    if (method === 'POST' && path === '/categories') {
      const shared = b.shared === true;
      if (shared && current.user.role !== 'admin') {
        return error(403, 'forbidden');
      }
      if (!String(b.name).trim()) return error(422, 'empty_name');
      const category: Category = {
        id: newId(),
        scope: shared ? 'household' : 'personal',
        owner_user_id: shared ? null : current.user.id,
        key: null,
        name: String(b.name).trim(),
        kind: b.kind as Category['kind'],
        color: b.color as Category['color'],
        archived: false,
      };
      state.categories.push(category);
      return json(201, category);
    }
    const categoryMatch = /^\/categories\/([^/]+)(\/archive|\/promote)?$/.exec(
      path,
    );
    if (categoryMatch) {
      const [, categoryId = '', action = ''] = categoryMatch;
      const category = state.categories.find((c) => c.id === categoryId);
      if (!category) return error(404, 'not_found');
      if (method === 'PATCH' && action === '') {
        if ('name' in b) category.name = String(b.name).trim();
        if ('kind' in b) category.kind = b.kind as Category['kind'];
        if ('color' in b) category.color = b.color as Category['color'];
        return json(200, category);
      }
      if (method === 'POST' && action === '/archive') {
        category.archived = true;
        return json(200, category);
      }
      if (method === 'POST' && action === '/restore') {
        category.archived = false;
        return json(200, category);
      }
      if (method === 'POST' && action === '/promote') {
        if (current.user.role !== 'admin') return error(403, 'forbidden');
        category.scope = 'household';
        category.owner_user_id = null;
        for (const rows of Object.values(state.transactions)) {
          for (const row of rows) {
            if (row.category?.id === category.id) {
              row.category.scope = 'household';
              row.category.owner_user_id = null;
            }
          }
        }
        return json(200, category);
      }
    }
    if (method === 'GET' && path === '/rules') {
      return json(200, state.rules);
    }
    if (method === 'POST' && path === '/rules') {
      const terms = (Array.isArray(b.terms) ? b.terms : []).map((term) =>
        String(term).toLocaleLowerCase(),
      );
      if (terms.length === 0) return error(422, 'empty_rule_terms');
      const transactionId = String(b.transaction_id);
      const accountId = Object.keys(state.transactions).find((id) =>
        state.transactions[id]?.some((row) => row.id === transactionId),
      );
      const account = state.accounts.find((a) => a.id === accountId);
      if (!account) return error(404, 'not_found');
      const shared = (state.access[account.id]?.length ?? 0) > 1;
      const category = state.categories.find(
        (c) => c.id === String(b.category_id),
      );
      if (!category) return error(404, 'not_found');
      if (shared && category.scope !== 'household') {
        return error(404, 'not_found');
      }
      const rule: Rule = {
        id: newId(),
        scope: shared ? 'account' : 'personal',
        owner_user_id: shared ? null : current.user.id,
        account_id: shared ? account.id : null,
        category_id: category.id,
        terms,
        match_mode: (b.match_mode as Rule['match_mode']) ?? 'any',
        priority: Number(b.priority ?? 0),
      };
      state.rules.push(rule);
      return json(201, rule);
    }
    const ruleMatch = /^\/rules\/([^/]+)(\/preview|\/apply)?$/.exec(path);
    if (ruleMatch) {
      const [, ruleId = '', action = ''] = ruleMatch;
      const rule = state.rules.find((r) => r.id === ruleId);
      if (!rule) return error(404, 'not_found');
      const words = (label: string) =>
        label
          .split(/[^\p{L}\p{N}]+/u)
          .filter(Boolean)
          .map((word) => word.toLocaleLowerCase());
      const matches = (label: string) => {
        const found = words(label);
        return rule.match_mode === 'all'
          ? rule.terms.every((term) => found.includes(term))
          : rule.terms.some((term) => found.includes(term));
      };
      const candidates = () => {
        const accountIds = Object.keys(state.transactions).filter((id) => {
          const visibleHere = state.access[id]?.some(
            (entry) => entry.user_id === current.user.id,
          );
          if (!visibleHere) return false;
          if (rule.scope === 'account') return id === rule.account_id;
          return (state.access[id]?.length ?? 0) === 1;
        });
        return accountIds.flatMap((id) =>
          (state.transactions[id] ?? []).filter(
            (row) => !row.category && matches(row.label),
          ),
        );
      };
      if (method === 'GET' && action === '/preview') {
        return json(200, { rule, transactions: candidates() });
      }
      if (method === 'POST' && action === '/apply') {
        const category = state.categories.find(
          (c) => c.id === rule.category_id,
        );
        const rows = candidates();
        if (category) {
          for (const row of rows) {
            row.category = { ...category };
          }
        }
        return json(200, { updated: rows.length });
      }
      if (method === 'PATCH' && action === '') {
        if ('category_id' in b) rule.category_id = String(b.category_id);
        if ('terms' in b)
          rule.terms = (b.terms as string[]).map((term) =>
            term.toLocaleLowerCase(),
          );
        if ('match_mode' in b)
          rule.match_mode = b.match_mode as Rule['match_mode'];
        if ('priority' in b) rule.priority = Number(b.priority);
        return json(200, rule);
      }
      if (method === 'DELETE' && action === '') {
        state.rules = state.rules.filter((r) => r.id !== rule.id);
        return json(204);
      }
    }
    if (method === 'GET' && path === '/budgets') {
      const year = Number(url.searchParams.get('year'));
      const month = Number(url.searchParams.get('month'));
      return json(
        200,
        state.budgets.map((budget) => budgetView(budget, year, month)),
      );
    }
    if (method === 'POST' && path === '/budgets') {
      const category = state.categories.find(
        (candidate) => candidate.id === b.category_id,
      );
      if (!category) return error(404, 'not_found');
      if (category.kind !== 'expense') {
        return error(422, 'not_an_expense_category');
      }
      if (state.budgets.some((budget) => budget.category.id === category.id)) {
        return error(409, 'conflict');
      }
      const currency = String(b.currency ?? 'EUR');
      const year = Number(b.year);
      const month = Number(b.month);
      const budget: Budget = {
        id: newId(),
        category: {
          id: category.id,
          key: category.key,
          name: category.name,
          kind: category.kind,
          color: category.color,
          archived: category.archived,
          scope: category.scope,
          owner_user_id: category.owner_user_id,
        },
        currency,
        minor_digits: MINOR_DIGITS[currency] ?? 2,
        limit_minor: Number(b.limit_minor),
        spent_minor: 0,
        remaining_minor: Number(b.limit_minor),
        year,
        month,
      };
      state.budgets.push(budget);
      return json(201, budgetView(budget, year, month));
    }
    const budgetTransactionsMatch = /^\/budgets\/([^/]+)\/transactions$/.exec(
      path,
    );
    if (method === 'GET' && budgetTransactionsMatch) {
      const budget = state.budgets.find(
        (candidate) => candidate.id === budgetTransactionsMatch[1],
      );
      if (!budget) return error(404, 'not_found');
      const year = Number(url.searchParams.get('year'));
      const month = Number(url.searchParams.get('month'));
      const limit = Number(url.searchParams.get('limit') ?? 100);
      const cursor = url.searchParams.get('cursor');
      const token = `${year}|${month}`;
      if (!cursorMatches(cursor, token)) return error(422, 'invalid_cursor');
      const rows = budgetRows(budget, year, month).sort(
        (a, b) =>
          b.booking_date.localeCompare(a.booking_date) ||
          b.id.localeCompare(a.id),
      );
      const { page, next } = paginate(rows, limit, cursor, token);
      return json(200, {
        budget: budgetView(budget, year, month),
        transactions: page,
        next_cursor: next,
      });
    }
    if (method === 'GET' && path === '/transactions') {
      const limit = Number(url.searchParams.get('limit') ?? 100);
      const cursor = url.searchParams.get('cursor');
      const categoryId = url.searchParams.get('category_id');
      const uncategorized = url.searchParams.get('uncategorized') === 'true';
      const dateFrom = url.searchParams.get('date_from');
      const dateTo = url.searchParams.get('date_to');
      if (categoryId && uncategorized) return error(422, 'invalid_query');
      if (dateFrom && dateTo && dateFrom > dateTo) {
        return error(422, 'invalid_date_range');
      }
      const token = `${categoryId ?? ''}|${uncategorized ? '1' : '0'}|${dateFrom ?? ''}|${dateTo ?? ''}`;
      if (!cursorMatches(cursor, token)) return error(422, 'invalid_cursor');
      if (categoryId) {
        const category = state.categories.find((c) => c.id === categoryId);
        const pickable =
          category &&
          !category.archived &&
          (category.scope === 'household' ||
            category.owner_user_id === current.user.id);
        if (!pickable) return error(404, 'not_found');
      }
      const rows = Object.entries(state.transactions)
        .filter(([accountId]) =>
          state.access[accountId]?.some(
            (entry) => entry.user_id === current.user.id,
          ),
        )
        .flatMap(([, entries]) => entries)
        .filter(
          (tx) =>
            (!categoryId || tx.category?.id === categoryId) &&
            (!uncategorized || !tx.category) &&
            (!dateFrom || tx.booking_date >= dateFrom) &&
            (!dateTo || tx.booking_date <= dateTo),
        )
        .sort(
          (a, b) =>
            b.booking_date.localeCompare(a.booking_date) ||
            b.id.localeCompare(a.id),
        );
      const { page, next } = paginate(rows, limit, cursor, token);
      return json(200, { transactions: page, next_cursor: next });
    }
    const budgetMatch = /^\/budgets\/([^/]+)$/.exec(path);
    if (budgetMatch) {
      const budget = state.budgets.find(
        (candidate) => candidate.id === budgetMatch[1],
      );
      if (!budget) return error(404, 'not_found');
      if (method === 'PATCH') {
        budget.limit_minor = Number(b.limit_minor);
        const year = Number(b.year);
        const month = Number(b.month);
        return json(200, budgetView(budget, year, month));
      }
      if (method === 'DELETE') {
        state.budgets = state.budgets.filter(
          (candidate) => candidate.id !== budget.id,
        );
        return json(204);
      }
    }
    if (method === 'POST' && path === '/accounts') {
      const account: Account = {
        id: newId(),
        name: String(b.name),
        kind: b.kind as Account['kind'],
        currency: String(b.currency),
        minor_digits: MINOR_DIGITS[String(b.currency)] ?? 2,
        iban: (b.iban as string | null) ?? null,
        balance_minor: (b.balance_minor as number | null) ?? null,
        permission: 'owner',
      };
      state.accounts.push(account);
      state.access[account.id] = [
        { user_id: current.user.id, permission: 'owner' },
      ];
      state.transactions[account.id] = [];
      return json(201, visible(account.id));
    }
    const transactionMatch = /^\/transactions\/([^/]+)$/.exec(path);
    if (method === 'PATCH' && transactionMatch) {
      const transactionId = transactionMatch[1] ?? '';
      for (const rows of Object.values(state.transactions)) {
        const transaction = rows.find((t) => t.id === transactionId);
        if (!transaction) continue;
        const account = visible(transaction.account_id);
        if (!account) return error(404, 'not_found');
        if (account.permission === 'read') return error(403, 'forbidden');
        const chosen = b.category_id
          ? state.categories.find((c) => c.id === b.category_id)
          : undefined;
        transaction.category = chosen
          ? {
              id: chosen.id,
              key: chosen.key,
              name: chosen.name,
              kind: chosen.kind,
              color: chosen.color,
              archived: chosen.archived,
              scope: chosen.scope,
              owner_user_id: chosen.owner_user_id,
            }
          : null;
        return json(200, transaction);
      }
      return error(404, 'not_found');
    }
    const accountMatch = /^\/accounts\/([^/]+)(\/.*)?$/.exec(path);
    if (accountMatch) {
      const [, accountId = '', rest = ''] = accountMatch;
      const account = visible(accountId);
      if (!account) return error(404, 'not_found');
      if (method === 'GET' && rest === '') return json(200, account);
      if (method === 'PATCH' && rest === '') {
        if (account.permission !== 'owner') return error(403, 'forbidden');
        const stored = state.accounts.find((a) => a.id === accountId);
        if (!stored) return error(404, 'not_found');
        if ('name' in b) {
          const name = String(b.name).trim();
          if (!name) return error(422, 'empty_name');
          stored.name = name;
        }
        if ('balance_minor' in b) {
          stored.balance_minor = b.balance_minor as number | null;
        }
        return json(200, visible(accountId));
      }
      if (method === 'GET' && rest === '/transactions') {
        const limit = Number(url.searchParams.get('limit') ?? '100');
        return json(200, (state.transactions[accountId] ?? []).slice(0, limit));
      }
      if (method === 'POST' && rest === '/transactions') {
        if (account.permission === 'read') return error(403, 'forbidden');
        const chosen = b.category_id
          ? state.categories.find((c) => c.id === b.category_id)
          : undefined;
        const tx: Transaction = {
          id: newId(),
          account_id: accountId,
          booking_date: String(b.booking_date),
          value_date: null,
          amount_minor: Number(b.amount_minor),
          currency: String(b.currency),
          minor_digits: account.minor_digits,
          label: String(b.label),
          status: 'booked',
          category: chosen
            ? {
                id: chosen.id,
                key: chosen.key,
                name: chosen.name,
                kind: chosen.kind,
                color: chosen.color,
                archived: chosen.archived,
                scope: chosen.scope,
                owner_user_id: chosen.owner_user_id,
              }
            : null,
        };
        state.transactions[accountId] = [
          tx,
          ...(state.transactions[accountId] ?? []),
        ];
        return json(201, tx);
      }
      if (rest.startsWith('/access')) {
        if (account.permission !== 'owner') return error(403, 'forbidden');
        if (method === 'GET') return json(200, state.access[accountId] ?? []);
        const userId = rest.split('/')[2] ?? '';
        const list = (state.access[accountId] ?? []).filter(
          (a) => a.user_id !== userId,
        );
        if (method === 'PUT') {
          list.push({
            user_id: userId,
            permission: b.permission as Access['permission'],
          });
        }
        state.access[accountId] = list;
        return json(204);
      }
    }
    if (method === 'GET' && path === '/invitations') {
      if (current.user.role !== 'admin') return error(403, 'forbidden');
      return json(200, state.invitations);
    }
    if (method === 'POST' && path === '/invitations') {
      if (current.user.role !== 'admin') return error(403, 'forbidden');
      const invitation: Invitation = {
        id: newId(),
        role: b.role as Invitation['role'],
        created_by: current.user.id,
        created_at: '2026-11-10T10:00:00.000000Z',
        expires_at: '2099-11-17T10:00:00.000000Z',
        accepted_at: null,
        accepted_by: null,
      };
      state.invitations.unshift(invitation);
      return json(201, { invitation, token: 'fake-invitation-token' });
    }
    const invitationMatch = /^\/invitations\/([^/]+)$/.exec(path);
    if (method === 'DELETE' && invitationMatch) {
      if (current.user.role !== 'admin') return error(403, 'forbidden');
      const invitation = state.invitations.find(
        (i) => i.id === invitationMatch[1],
      );
      if (!invitation) return error(404, 'not_found');
      if (invitation.accepted_at) return error(409, 'invitation_accepted');
      state.invitations = state.invitations.filter((i) => i !== invitation);
      return json(204);
    }
    const connections = handleConnections(state, method, path, b);
    if (connections) return connections;
    if (method === 'GET' && path === '/tokens') return json(200, state.tokens);
    if (method === 'POST' && path === '/tokens') {
      const token: ApiToken = {
        id: newId(),
        name: String(b.name),
        created_at: '2026-11-10T10:00:00.000000Z',
        expires_at: null,
        last_used_at: null,
      };
      state.tokens.push(token);
      return json(201, { token, secret: 'fake-api-token-secret' });
    }
    const tokenMatch = /^\/tokens\/([^/]+)$/.exec(path);
    if (method === 'DELETE' && tokenMatch) {
      state.tokens = state.tokens.filter((t) => t.id !== tokenMatch[1]);
      return json(204);
    }
    return error(404, 'not_found');
  }

  const fetchMock = vi.fn((input: RequestInfo | URL) =>
    handle(input instanceof Request ? input : new Request(input)),
  );
  vi.stubGlobal('fetch', fetchMock);
  return { state, requests, fetchMock };
}

/** The connection routes, for the signed-in member. */
function handleConnections(
  state: FakeState,
  method: string,
  path: string,
  b: Record<string, unknown>,
): Response | null {
  const syncRoute =
    path === '/connectors' ||
    path.startsWith('/connectors/') ||
    path.startsWith('/connections') ||
    path.startsWith('/bank-applications') ||
    path.startsWith('/challenges/') ||
    path.startsWith('/sync-jobs/');
  if (!syncRoute) return null;
  if (state.syncUnavailable) return error(503, 'sync_unavailable');
  if (method === 'GET' && path === '/connectors') {
    return json(200, state.connectors);
  }
  if (method === 'GET' && path === '/bank-applications') {
    return json(200, state.applications);
  }
  if (method === 'POST' && path === '/bank-applications') {
    const connector = state.connectors.find((c) => c.id === b.connector_id);
    if (!connector) return error(422, 'unknown_connector');
    let credential: Record<string, string>;
    try {
      credential = JSON.parse(String(b.credential)) as Record<string, string>;
    } catch {
      return error(422, 'invalid_credential');
    }
    if (!credential.application_id || !credential.private_key) {
      return error(422, 'invalid_credential');
    }
    const application: Application = {
      id: newId(),
      connector_id: connector.id,
      name: String(b.name),
      created_at: new Date().toISOString(),
    };
    state.applicationCredentials.push(String(b.credential));
    state.applications.push(application);
    return json(201, application);
  }
  const applicationAspsps = /^\/bank-applications\/([^/]+)\/aspsps$/.exec(path);
  if (method === 'POST' && applicationAspsps) {
    const application = state.applications.find(
      (candidate) => candidate.id === applicationAspsps[1],
    );
    if (!application) return error(404, 'not_found');
    return json(200, ASPSPS);
  }
  const applicationCredential =
    /^\/bank-applications\/([^/]+)\/credential$/.exec(path);
  if (method === 'PUT' && applicationCredential) {
    const application = state.applications.find(
      (candidate) => candidate.id === applicationCredential[1],
    );
    if (!application) return error(404, 'not_found');
    state.applicationCredentials.push(String(b.credential));
    return json(204);
  }
  const applicationMatch = /^\/bank-applications\/([^/]+)$/.exec(path);
  if (method === 'DELETE' && applicationMatch) {
    const before = state.applications.length;
    state.applications = state.applications.filter(
      (candidate) => candidate.id !== applicationMatch[1],
    );
    return before === state.applications.length
      ? error(404, 'not_found')
      : json(204);
  }
  const aspspsMatch = /^\/connectors\/([^/]+)\/aspsps$/.exec(path);
  if (method === 'POST' && aspspsMatch) {
    const connector = state.connectors.find((c) => c.id === aspspsMatch[1]);
    // The server answers `invalid_credential` for an unknown connector too.
    if (!connector) return error(422, 'invalid_credential');
    let credential: Record<string, string>;
    try {
      credential = JSON.parse(String(b.credential)) as Record<string, string>;
    } catch {
      return error(422, 'invalid_credential');
    }
    if (!credential.application_id || !credential.private_key) {
      return error(422, 'invalid_credential');
    }
    // Test-only stand-ins for a refused application and an empty bank list.
    if (credential.application_id === 'broken-application') {
      return error(422, 'invalid_credential');
    }
    if (credential.application_id === 'empty-application') {
      return json(200, []);
    }
    const country = typeof b.country === 'string' ? b.country : undefined;
    return json(
      200,
      ASPSPS.filter((bank) => !country || bank.country === country),
    );
  }
  if (method === 'GET' && path === '/connections') {
    return json(200, state.connections);
  }
  if (method === 'POST' && path === '/connections') {
    if (state.failConnections) return error(500, 'connection_failed');
    const connector = state.connectors.find((c) => c.id === b.connector_id);
    if (!connector) return error(422, 'unknown_connector');
    const credential = JSON.parse(String(b.credential)) as Record<
      string,
      string
    >;
    const application =
      typeof b.application === 'string'
        ? state.applications.find((candidate) => candidate.id === b.application)
        : undefined;
    if (typeof b.application === 'string' && !application) {
      return error(404, 'not_found');
    }
    // With an application, the body carries only the bank choice; the
    // application supplies the rest. Only declared, required fields must be
    // there: a blank optional field is left out by the form.
    const fields = connector.credential_fields.filter(
      (field) =>
        !application ||
        (field.name !== 'application_id' && field.name !== 'private_key'),
    );
    const declared = new Set(
      connector.credential_fields.map((field) => field.name),
    );
    const received = Object.keys(credential);
    if (
      received.some((name) => !declared.has(name)) ||
      fields.some(
        (field) => field.required && !received.includes(field.name),
      ) ||
      Object.values(credential).some((v) => !v)
    ) {
      return error(422, 'invalid_credential');
    }
    state.credentials.push(String(b.credential));
    const id = newId();
    const connection = fakeConnection({
      id,
      connector_id: connector.id,
      application_id: application?.id ?? null,
      source: connector.id === 'enable-banking' ? 'enable_banking' : 'direct',
      latest_job: null,
    });
    state.connections.push(connection);
    return json(201, connection);
  }
  const challengeMatch = /^\/challenges\/([^/]+)\/answer$/.exec(path);
  if (method === 'POST' && challengeMatch) {
    if (state.rejectAnswer) return error(422, 'invalid_answer');
    const connection = state.connections.find(
      (c) => c.challenge?.id === challengeMatch[1],
    );
    if (!connection) return error(404, 'not_found');
    state.answers.push(String(b.answer));
    connection.challenge = null;
    return json(204);
  }
  const jobMatch = /^\/sync-jobs\/([^/]+)$/.exec(path);
  if (method === 'GET' && jobMatch) {
    const job = state.connections
      .flatMap((c) => [c.active_job, c.latest_job])
      .find((j) => j?.id === jobMatch[1]);
    return job ? json(200, job) : error(404, 'not_found');
  }
  const match = /^\/connections\/([^/]+)(\/.*)?$/.exec(path);
  const connection = state.connections.find((c) => c.id === match?.[1]);
  if (!match || !connection) return error(404, 'not_found');
  const rest = match[2] ?? '';
  if (method === 'GET' && rest === '') return json(200, connection);
  if (method === 'DELETE' && rest === '') {
    state.connections = state.connections.filter((c) => c !== connection);
    return json(204);
  }
  if (method === 'GET' && rest === '/challenge') {
    return connection.challenge ? json(200, connection.challenge) : json(204);
  }
  if (method === 'PUT' && rest === '/schedule') {
    const interval = Number(b.interval_seconds);
    if (interval < 3600 || interval > 604800) {
      return error(422, 'invalid_interval');
    }
    connection.schedule = {
      interval_seconds: interval,
      enabled: Boolean(b.enabled),
      next_run_at: '2026-11-10T16:00:00.000000Z',
    };
    return json(200, connection);
  }
  const hasEnableBanking = state.connections.some(
    (c) => c.connector_id === 'enable-banking',
  );
  if (method === 'PUT' && rest === '/source') {
    if (connection.connector_id === 'enable-banking') {
      return error(409, 'not_a_direct_connection');
    }
    if (b.source === connection.source) {
      return error(409, 'source_already_active');
    }
    if (b.source === 'enable_banking' && !hasEnableBanking) {
      return error(409, 'enable_banking_required');
    }
    connection.source = b.source as Connection['source'];
    connection.proposal = null;
    return json(200, connection);
  }
  if (method === 'POST' && rest === '/proposal/accept') {
    if (!connection.proposal) return error(409, 'no_proposal');
    if (!hasEnableBanking) return error(409, 'enable_banking_required');
    connection.source = 'enable_banking';
    connection.proposal = null;
    return json(200, connection);
  }
  if (method === 'POST' && rest === '/proposal/dismiss') {
    if (!connection.proposal) return error(409, 'no_proposal');
    connection.proposal = null;
    return json(204);
  }
  if (method === 'POST' && rest === '/sync') {
    if (state.failSync) return error(500, 'sync_failed');
    if (connection.active_job?.status === 'running') {
      return error(409, 'sync_conflict');
    }
    const job = connection.active_job ?? {
      id: newId(),
      connection_id: connection.id,
      status: 'queued' as const,
      trigger: 'user_interactive' as const,
      attempts: 0,
      created_at: '2026-11-10T11:00:00.000000Z',
      finished_at: null,
    };
    job.status = 'queued';
    job.trigger = 'user_interactive';
    connection.active_job = job;
    connection.latest_job = job;
    connection.needs_user_action = false;
    return json(202, job);
  }
  return error(404, 'not_found');
}
