// SPDX-License-Identifier: AGPL-3.0-or-later
// The all-transactions list: every visible account, category filters,
// cursor paging and the category picker in each row, against the in-memory
// API.
import { fireEvent, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import type {
  Account,
  Category,
  Transaction,
  TransactionCategory,
} from './api/client';
import { JANE, householdState, installFakeApi } from './test/fakeApi';
import { renderApp } from './test/render';

const JOINT: Account = {
  id: '00000000-0000-7000-8000-0000000000a1',
  name: 'Joint current account',
  kind: 'checking',
  currency: 'EUR',
  minor_digits: 2,
  iban: null,
  balance_minor: null,
  permission: 'owner',
};

const SAVINGS: Account = {
  ...JOINT,
  id: '00000000-0000-7000-8000-0000000000a2',
  name: 'Savings account',
};

const GROCERIES: Category = {
  id: '00000000-0000-7000-8000-0000000000c1',
  scope: 'household',
  owner_user_id: null,
  key: 'groceries',
  name: 'Groceries',
  kind: 'expense',
  color: 'pine',
  archived: false,
};

const MISC: Category = {
  ...GROCERIES,
  id: '00000000-0000-7000-8000-0000000000c2',
  key: null,
  name: 'Fake misc',
  color: 'slate',
};

function categoryOf(category: Category): TransactionCategory {
  return {
    id: category.id,
    key: category.key,
    name: category.name,
    kind: category.kind,
    color: category.color,
    archived: category.archived,
    scope: category.scope,
    owner_user_id: category.owner_user_id,
  };
}

function transaction(
  id: string,
  accountId: string,
  label: string,
  category: Category | null = null,
  bookingDate = '2026-03-01',
): Transaction {
  return {
    id,
    account_id: accountId,
    booking_date: bookingDate,
    value_date: null,
    amount_minor: -1_000,
    currency: 'EUR',
    minor_digits: 2,
    label,
    status: 'booked',
    category: category ? categoryOf(category) : null,
  };
}

function state(transactions: Record<string, Transaction[]>) {
  return householdState({
    session: JANE.user.id,
    accounts: [JOINT, SAVINGS],
    access: {
      [JOINT.id]: [{ user_id: JANE.user.id, permission: 'owner' }],
      [SAVINGS.id]: [{ user_id: JANE.user.id, permission: 'owner' }],
    },
    transactions,
    categories: [GROCERIES, MISC],
  });
}

describe('all transactions', () => {
  it('lists every visible account and pages with a cursor', async () => {
    const user = userEvent.setup();
    const many: Transaction[] = Array.from({ length: 150 }, (_, i) =>
      transaction(
        `00000000-0000-7000-8000-${String(1000 + i).padStart(12, '0')}`,
        i % 2 === 0 ? JOINT.id : SAVINGS.id,
        `Purchase ${i + 1}`,
      ),
    );
    const { requests } = installFakeApi(state({ [JOINT.id]: many, [SAVINGS.id]: [] }));
    renderApp('/transactions');

    expect(await screen.findByText('Purchase 150')).toBeInTheDocument();
    expect(screen.queryByText('Purchase 50')).not.toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: 'Load more' }));
    expect(await screen.findByText('Purchase 50')).toBeInTheDocument();

    const queries = requests
      .filter((request) => request.path === '/transactions')
      .map((request) => request.query);
    expect(queries[0]).toBe('limit=100');
    expect(queries[1]).toMatch(/^limit=100&cursor=/);
  });

  it('filters by category and by no category at all', async () => {
    const user = userEvent.setup();
    installFakeApi(
      state({
        [JOINT.id]: [
          transaction('00000000-0000-7000-8000-0000000000e1', JOINT.id, 'Fake grocer', GROCERIES),
          transaction('00000000-0000-7000-8000-0000000000e2', JOINT.id, 'Fake misc row', MISC),
          transaction('00000000-0000-7000-8000-0000000000e3', SAVINGS.id, 'Fake uncategorized'),
        ],
      }),
    );
    renderApp('/transactions');

    expect(await screen.findByText('Fake grocer')).toBeInTheDocument();
    expect(screen.getByText('Fake misc row')).toBeInTheDocument();
    expect(screen.getByText('Fake uncategorized')).toBeInTheDocument();

    const filter = screen.getByLabelText('Category');
    await user.selectOptions(filter, GROCERIES.id);
    await waitFor(() =>
      expect(screen.queryByText('Fake misc row')).not.toBeInTheDocument(),
    );
    expect(screen.getByText('Fake grocer')).toBeInTheDocument();
    expect(screen.queryByText('Fake uncategorized')).not.toBeInTheDocument();

    await user.selectOptions(filter, 'uncategorized');
    expect(await screen.findByText('Fake uncategorized')).toBeInTheDocument();
    expect(screen.queryByText('Fake grocer')).not.toBeInTheDocument();
  });

  it('shows nothing away when a filter matches no transaction', async () => {
    const user = userEvent.setup();
    installFakeApi(
      state({
        [JOINT.id]: [
          transaction('00000000-0000-7000-8000-0000000000e1', JOINT.id, 'Fake grocer', GROCERIES),
        ],
      }),
    );
    renderApp('/transactions');
    expect(await screen.findByText('Fake grocer')).toBeInTheDocument();

    await user.selectOptions(screen.getByLabelText('Category'), 'uncategorized');
    expect(await screen.findByText('No transaction matches')).toBeInTheDocument();
    expect(
      screen.getByText('Try another category, or clear the filter.'),
    ).toBeInTheDocument();
  });

  it('filters by booking-date range, inclusive', async () => {
    const { requests } = installFakeApi(
      state({
        [JOINT.id]: [
          transaction(
            '00000000-0000-7000-8000-0000000000f1',
            JOINT.id,
            'Fake march',
            null,
            '2026-03-10',
          ),
          transaction(
            '00000000-0000-7000-8000-0000000000f2',
            JOINT.id,
            'Fake april',
            null,
            '2026-04-10',
          ),
        ],
      }),
    );
    renderApp('/transactions');

    expect(await screen.findByText('Fake march')).toBeInTheDocument();
    expect(screen.getByText('Fake april')).toBeInTheDocument();

    fireEvent.change(screen.getByLabelText('From'), {
      target: { value: '2026-04-01' },
    });
    expect(await screen.findByText('Fake april')).toBeInTheDocument();
    expect(screen.queryByText('Fake march')).not.toBeInTheDocument();

    fireEvent.change(screen.getByLabelText('To'), {
      target: { value: '2026-04-10' },
    });
    await waitFor(() =>
      expect(screen.getByText('Fake april')).toBeInTheDocument(),
    );
    const filtered = requests
      .filter((request) => request.path === '/transactions')
      .at(-1);
    expect(filtered?.query).toContain('date_from=2026-04-01');
    expect(filtered?.query).toContain('date_to=2026-04-10');
  });

  it('opens a transaction and creates a rule from its label', async () => {
    const user = userEvent.setup();
    const { requests } = installFakeApi(
      state({
        [JOINT.id]: [
          transaction(
            '00000000-0000-7000-8000-0000000000e1',
            JOINT.id,
            'Fake grocer',
            GROCERIES,
          ),
        ],
        [SAVINGS.id]: [],
      }),
    );
    renderApp('/transactions');

    await user.click(
      await screen.findByRole('button', { name: /Fake grocer/ }),
    );
    const details = await screen.findByRole('dialog', { name: 'Transaction' });
    await user.click(
      within(details).getByRole('button', { name: 'Create a rule' }),
    );
    const rule = await screen.findByRole('dialog', { name: 'Create a rule' });
    await user.click(within(rule).getByRole('checkbox', { name: 'Fake' }));
    await user.selectOptions(
      within(rule).getByLabelText('Category'),
      GROCERIES.id,
    );
    await user.click(
      within(rule).getByRole('button', { name: 'Create the rule' }),
    );

    await waitFor(() =>
      expect(
        screen.queryByRole('dialog', { name: 'Create a rule' }),
      ).not.toBeInTheDocument(),
    );
    expect(
      requests.find((request) => request.method === 'POST' && request.path === '/rules'),
    ).toMatchObject({
      body: {
        transaction_id: '00000000-0000-7000-8000-0000000000e1',
        category_id: GROCERIES.id,
        terms: ['Fake'],
        match_mode: 'any',
        priority: 10,
      },
    });
  });

  it('refreshes an account list after an inline recategorization', async () => {
    const user = userEvent.setup();
    installFakeApi(
      state({
        [JOINT.id]: [
          transaction(
            '00000000-0000-7000-8000-0000000000e1',
            JOINT.id,
            'Fake grocer',
          ),
        ],
        [SAVINGS.id]: [],
      }),
    );
    renderApp(`/accounts/${JOINT.id}`);
    expect(await screen.findByText('Fake grocer')).toBeInTheDocument();

    const sidebar = document.querySelector('.sd-nav--desktop') as HTMLElement;
    await user.click(within(sidebar).getByRole('link', { name: 'Transactions' }));
    await user.selectOptions(
      await screen.findByLabelText('Category for Fake grocer'),
      GROCERIES.id,
    );
    expect(await screen.findByText('Category updated.')).toBeInTheDocument();

    await user.click(within(sidebar).getByRole('link', { name: 'Accounts' }));
    await user.click(
      await screen.findByRole('link', { name: /Joint current account/ }),
    );
    expect(await screen.findByText('Groceries')).toBeInTheDocument();
  });

  it('recategorizes a row in place', async () => {
    const user = userEvent.setup();
    const { requests } = installFakeApi(
      state({
        [JOINT.id]: [
          transaction('00000000-0000-7000-8000-0000000000e1', JOINT.id, 'Fake grocer'),
        ],
        [SAVINGS.id]: [],
      }),
    );
    renderApp('/transactions');

    const picker = await screen.findByLabelText('Category for Fake grocer');
    await user.selectOptions(picker, MISC.id);

    expect(await screen.findByText('Category updated.')).toBeInTheDocument();
    await waitFor(() =>
      expect(
        requests.some(
          (request) =>
            request.method === 'PATCH' &&
            request.path ===
              '/transactions/00000000-0000-7000-8000-0000000000e1',
        ),
      ).toBe(true),
    );
    // The list refetches so the row shows its new category.
    const last = requests
      .filter((request) => request.path === '/transactions')
      .at(-1);
    expect(last?.query).toBe('limit=100');
    const row = screen.getByText('Fake grocer').closest('tr');
    expect(within(row!).getByLabelText('Category for Fake grocer')).toHaveValue(
      MISC.id,
    );
  });
});
