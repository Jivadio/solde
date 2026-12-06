// SPDX-License-Identifier: AGPL-3.0-or-later
// Internal transfers (issue #51): a transfer whose other side is on an
// account the member cannot see reads "Internal transfer (account not
// visible)", with nothing about that side; a visible one reads "Internal
// transfer".
import { screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import type { Account, Transaction } from './api/client';
import { JANE, JOHN, householdState, installFakeApi } from './test/fakeApi';
import { renderApp } from './test/render';

const JOINT: Account = {
  id: '00000000-0000-7000-8000-0000000000b1',
  name: 'Joint current account',
  kind: 'checking',
  currency: 'EUR',
  minor_digits: 2,
  iban: null,
  balance_minor: 0,
  permission: 'owner',
};

function row(
  id: string,
  label: string,
  transfer: Transaction['transfer'],
): Transaction {
  return {
    id,
    account_id: JOINT.id,
    booking_date: '2026-10-28',
    value_date: null,
    amount_minor: 50_000,
    currency: 'EUR',
    minor_digits: 2,
    label,
    status: 'booked',
    transfer,
  };
}

function household(session: string, transactions: Transaction[]) {
  return householdState({
    session,
    accounts: [JOINT],
    access: {
      [JOINT.id]: [
        { user_id: JANE.user.id, permission: 'owner' },
        { user_id: JOHN.user.id, permission: 'read' },
      ],
    },
    transactions: { [JOINT.id]: transactions },
  });
}

describe('internal transfers', () => {
  it('says the other account is not visible, and nothing more', async () => {
    installFakeApi(
      household(JOHN.user.id, [
        row('00000000-0000-7000-8000-0000000000c1', 'Fake top-up', {
          counterpart: null,
        }),
        row('00000000-0000-7000-8000-0000000000c2', 'Fake refund', null),
      ]),
    );
    renderApp(`/accounts/${JOINT.id}`);
    expect(
      await screen.findByText('Internal transfer (account not visible)'),
    ).toBeInTheDocument();
    // Only the transfer row carries the badge.
    expect(screen.getAllByText(/Internal transfer/)).toHaveLength(1);
    expect(
      screen
        .getByText('Internal transfer (account not visible)')
        .closest('[title]'),
    ).toHaveAttribute(
      'title',
      'Money moved between two household accounts: not counted as spending or income.',
    );
  });

  it('marks a transfer whose other side the member can see', async () => {
    installFakeApi(
      household(JANE.user.id, [
        row('00000000-0000-7000-8000-0000000000c1', 'Fake top-up', {
          counterpart: {
            account_id: '00000000-0000-7000-8000-0000000000b2',
            transaction_id: '00000000-0000-7000-8000-0000000000c9',
          },
        }),
      ]),
    );
    renderApp(`/accounts/${JOINT.id}`);
    expect(await screen.findByText('Internal transfer')).toBeInTheDocument();
    expect(screen.queryByText(/not visible/)).not.toBeInTheDocument();
  });
});
