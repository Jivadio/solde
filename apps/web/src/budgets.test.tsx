// SPDX-License-Identifier: AGPL-3.0-or-later
// Budgets: the monthly list, its exact spending, and the create flow, against
// the in-memory API.
import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import type { Account, Budget, Category, Transaction } from './api/client';
import { JANE, householdState, installFakeApi } from './test/fakeApi';
import { renderApp } from './test/render';

const ACCOUNT: Account = {
  id: '00000000-0000-7000-8000-0000000000b1',
  name: 'Joint current account',
  kind: 'checking',
  currency: 'EUR',
  minor_digits: 2,
  iban: null,
  balance_minor: null,
  permission: 'owner',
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

const now = new Date();
const YEAR = now.getFullYear();
const MONTH = now.getMonth() + 1;
const MONTH_KEY = `${YEAR}-${String(MONTH).padStart(2, '0')}`;

function transaction(minor: number): Transaction {
  return {
    id: '00000000-0000-7000-8000-0000000000t1',
    account_id: ACCOUNT.id,
    booking_date: `${MONTH_KEY}-05`,
    value_date: null,
    amount_minor: minor,
    currency: 'EUR',
    minor_digits: 2,
    label: 'Fake grocer',
    status: 'booked',
    category: {
      id: GROCERIES.id,
      key: GROCERIES.key,
      name: GROCERIES.name,
      kind: GROCERIES.kind,
      color: GROCERIES.color,
      archived: false,
      scope: GROCERIES.scope,
      owner_user_id: null,
    },
  };
}

function budget(limit: number): Budget {
  return {
    id: '00000000-0000-7000-8000-0000000000d1',
    category: {
      id: GROCERIES.id,
      key: GROCERIES.key,
      name: GROCERIES.name,
      kind: GROCERIES.kind,
      color: GROCERIES.color,
      archived: false,
      scope: GROCERIES.scope,
      owner_user_id: null,
    },
    currency: 'EUR',
    minor_digits: 2,
    limit_minor: limit,
    spent_minor: 0,
    remaining_minor: limit,
    year: YEAR,
    month: MONTH,
  };
}

function state(spentMinor: number, budgets: Budget[] = []) {
  return householdState({
    session: JANE.user.id,
    accounts: [ACCOUNT],
    access: {
      [ACCOUNT.id]: [{ user_id: JANE.user.id, permission: 'owner' }],
    },
    transactions: { [ACCOUNT.id]: [transaction(spentMinor)] },
    budgets,
  });
}

describe('budgets', () => {
  it('shows spending, what is left and the days remaining', async () => {
    installFakeApi(state(-20_000, [budget(40_000)]));
    renderApp('/budgets');
    expect(
      await screen.findByRole('heading', { name: 'Budgets', level: 1 }),
    ).toBeInTheDocument();
    expect(await screen.findByText('50% used')).toBeInTheDocument();
    expect(screen.getByText('€200.00 of €400.00')).toBeInTheDocument();
    expect(
      screen.getByText(/€200\.00 left · \d+ days? left/),
    ).toBeInTheDocument();
  });

  it('updates the budget after a new categorized transaction', async () => {
    const user = userEvent.setup();
    installFakeApi(
      householdState({
        session: JANE.user.id,
        accounts: [ACCOUNT],
        access: {
          [ACCOUNT.id]: [{ user_id: JANE.user.id, permission: 'owner' }],
        },
        transactions: { [ACCOUNT.id]: [] },
        budgets: [budget(40_000)],
      }),
    );
    renderApp(`/accounts/${ACCOUNT.id}`);
    await screen.findByRole('heading', { name: ACCOUNT.name, level: 1 });
    expect(await screen.findByText('No transactions yet')).toBeInTheDocument();

    await user.click(
      (await screen.findAllByRole('button', { name: 'Add a transaction' }))[0]!,
    );
    const dialog = await screen.findByRole('dialog');
    await user.type(within(dialog).getByLabelText('Amount'), '100');
    await user.type(within(dialog).getByLabelText('Label'), 'Fake market');
    await user.selectOptions(
      within(dialog).getByLabelText('Category'),
      GROCERIES.id,
    );
    await user.click(
      within(dialog).getByRole('button', { name: 'Add the transaction' }),
    );

    const sidebar = document.querySelector('.sd-nav--desktop') as HTMLElement;
    await user.click(within(sidebar).getByRole('link', { name: 'Budgets' }));
    expect(
      await screen.findByText('€100.00 of €400.00'),
    ).toBeInTheDocument();
    expect(screen.getByText('25% used')).toBeInTheDocument();
  });

  it('repeats the same budget on every month', async () => {
    const user = userEvent.setup();
    installFakeApi(state(-20_000, [budget(40_000)]));
    renderApp('/budgets');
    expect(await screen.findByText('50% used')).toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: 'Next month' }));
    expect(await screen.findByText('€0.00 of €400.00')).toBeInTheDocument();
    expect(
      screen.queryByText('No budget this month.'),
    ).not.toBeInTheDocument();
  });

  it('marks a budget whose category is archived', async () => {
    const archived = budget(40_000);
    archived.category.archived = true;
    installFakeApi(state(-20_000, [archived]));
    renderApp('/budgets');
    expect(await screen.findByText('Archived')).toBeInTheDocument();
  });

  it('pages through a long budget list', async () => {
    const user = userEvent.setup();
    const rows: Transaction[] = Array.from({ length: 101 }, (_, index) => ({
      ...transaction(-1_000),
      id: `00000000-0000-7000-8000-${String(index).padStart(12, '0')}`,
      label: `Fake row ${index}`,
    }));
    installFakeApi(
      householdState({
        session: JANE.user.id,
        accounts: [ACCOUNT],
        access: {
          [ACCOUNT.id]: [{ user_id: JANE.user.id, permission: 'owner' }],
        },
        transactions: { [ACCOUNT.id]: rows },
        budgets: [budget(400_000)],
      }),
    );
    renderApp(
      `/budgets/${budget(400_000).id}/transactions?year=${YEAR}&month=${MONTH}`,
    );
    expect(await screen.findAllByText(/Fake row /)).toHaveLength(100);
    await user.click(screen.getByRole('button', { name: 'Load more' }));
    await waitFor(() =>
      expect(screen.getAllByText(/Fake row /)).toHaveLength(101),
    );
  });

  it('opens the transactions a budget counts', async () => {
    const user = userEvent.setup();
    installFakeApi(state(-20_000, [budget(40_000)]));
    const { router } = renderApp('/budgets');
    const link = await screen.findByRole('link', {
      name: 'See the transactions for Groceries',
    });
    await user.click(link);
    expect(
      await screen.findByRole('heading', { name: 'Groceries', level: 1 }),
    ).toBeInTheDocument();
    expect(await screen.findByText('Fake grocer')).toBeInTheDocument();
    expect(screen.getByText(/Joint current account/)).toBeInTheDocument();
    expect(router.state.location.pathname).toBe(
      '/budgets/00000000-0000-7000-8000-0000000000d1/transactions',
    );
  });

  it('says when a budget is exceeded', async () => {
    installFakeApi(state(-12_500, [budget(10_000)]));
    renderApp('/budgets');
    expect(await screen.findByText('Over by €25.00')).toBeInTheDocument();
    expect(screen.getByText(/Nothing left/)).toBeInTheDocument();
  });

  it('creates a budget for the current month', async () => {
    const user = userEvent.setup();
    installFakeApi(state(-20_000));
    renderApp('/budgets');
    expect(await screen.findByText('No budget this month.')).toBeInTheDocument();

    const addButtons = await screen.findAllByRole('button', {
      name: 'Add a budget',
    });
    await user.click(addButtons[0]!);

    const dialog = await screen.findByRole('dialog');
    await user.type(within(dialog).getByLabelText('Monthly limit'), '300');
    await user.click(within(dialog).getByRole('button', { name: 'Done' }));

    await waitFor(() =>
      expect(screen.queryByRole('dialog')).not.toBeInTheDocument(),
    );
    expect(await screen.findByText('€200.00 of €300.00')).toBeInTheDocument();
    expect(screen.getByText('66% used')).toBeInTheDocument();
  });
});
