// SPDX-License-Identifier: AGPL-3.0-or-later
// The app shell navigation: below `lg`, the bottom bar keeps four tabs plus
// "More", which reaches the rest of the sidebar's destinations.
import { screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { JANE, householdState, installFakeApi } from './test/fakeApi';
import { renderApp } from './test/render';

describe('app shell navigation', () => {
  it('keeps four tabs plus More on mobile', async () => {
    const user = userEvent.setup();
    installFakeApi(householdState({ session: JANE.user.id }));
    renderApp('/');
    await screen.findByRole('heading', { name: 'Overview', level: 1 });

    const mobile = document.querySelector('.sd-nav--mobile');
    expect(mobile).not.toBeNull();
    const bar = within(mobile as HTMLElement);
    expect(bar.getAllByRole('link')).toHaveLength(4);
    const more = bar.getByRole('button', { name: 'More' });
    await user.click(more);

    const menu = await screen.findByRole('menu', { name: 'More' });
    expect(
      within(menu)
        .getAllByRole('menuitem')
        .map((item) => item.textContent),
    ).toEqual(['Categories', 'Banks', 'Invitations', 'API tokens']);

    await user.click(within(menu).getByRole('menuitem', { name: 'Categories' }));
    expect(
      await screen.findByRole('heading', { name: 'Categories', level: 1 }),
    ).toBeInTheDocument();
  });

  it('keeps every destination in the sidebar', async () => {
    installFakeApi(householdState({ session: JANE.user.id }));
    renderApp('/');
    await screen.findByRole('heading', { name: 'Overview', level: 1 });

    const desktop = document.querySelector('.sd-nav--desktop');
    expect(desktop).not.toBeNull();
    expect(
      within(desktop as HTMLElement)
        .getAllByRole('link')
        .map((link) => link.textContent),
    ).toEqual([
      'Overview',
      'Accounts',
      'Transactions',
      'Budgets',
      'Categories',
      'Banks',
      'Invitations',
      'API tokens',
    ]);
  });
});
