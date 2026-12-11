// SPDX-License-Identifier: AGPL-3.0-or-later
// Banks screen, 2FA dialog and banners, against the in-memory API and a
// fake event stream (see test/fakeApi.ts and test/fakeEventSource.ts).
import { act, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { Challenge } from './api/client';
import {
  BANQUE_POSTALE,
  JANE,
  fakeConnection,
  householdState,
  installFakeApi,
  type FakeState,
} from './test/fakeApi';
import { installFakeEventSource } from './test/fakeEventSource';
import { renderApp } from './test/render';
import { FALLBACK_AFTER_MS, POLL_EVERY_MS } from './sync/SyncEvents';

const CONNECTION = fakeConnection();
const OTP: Challenge = {
  id: '00000000-0000-7000-8000-0000000000e1',
  connection_id: CONNECTION.id,
  kind: 'one_time_code',
  url: null,
};

function signedIn(overrides: Partial<FakeState> = {}) {
  return householdState({ session: JANE.user.id, ...overrides });
}

afterEach(() => {
  vi.useRealTimers();
});

describe('banks screen', () => {
  it('lists the connections with their state and schedule', async () => {
    installFakeApi(signedIn({ connections: [fakeConnection()] }));
    renderApp('/connections');
    const card = await screen.findByRole('region', { name: 'Fake Bank' });
    expect(within(card).getByText('Direct')).toBeInTheDocument();
    expect(within(card).getByText(/^Last synced on/)).toBeInTheDocument();
    expect(
      within(card).getByText('Automatic sync: Every 6 hours'),
    ).toBeInTheDocument();
    expect(
      within(card).getByRole('button', { name: 'Sync now' }),
    ).toBeEnabled();
  });

  it('says plainly when automatic sync is off', async () => {
    const base = fakeConnection();
    installFakeApi(
      signedIn({
        connections: [
          fakeConnection({
            schedule: base.schedule && { ...base.schedule, enabled: false },
          }),
        ],
      }),
    );
    renderApp('/connections');
    const card = await screen.findByRole('region', { name: 'Fake Bank' });
    expect(
      within(card).getByText('Automatic sync is off.'),
    ).toBeInTheDocument();
    expect(within(card).queryByText(/^Automatic sync:/)).toBeNull();
  });

  it('shows card-shaped placeholders while the banks load', async () => {
    installFakeApi(signedIn({ connections: [fakeConnection()] }));
    const { container } = renderApp('/connections');
    await waitFor(() =>
      expect(
        container.querySelectorAll('.sd-skeleton__block--card').length,
      ).toBeGreaterThan(0),
    );
    await screen.findByRole('region', { name: 'Fake Bank' });
  });

  it('warns when the bank consent is about to expire', async () => {
    const soon = new Date(Date.now() + 10 * 24 * 60 * 60 * 1000).toISOString();
    installFakeApi(
      signedIn({
        connections: [fakeConnection({ consent_valid_until: soon })],
      }),
    );
    renderApp('/connections');
    const card = await screen.findByRole('region', { name: 'Fake Bank' });
    expect(
      within(card).getByText(/^Consent for Fake Bank expires on/),
    ).toBeInTheDocument();
    expect(
      within(card).getByText('Renew it before then to keep syncing.'),
    ).toBeInTheDocument();
  });

  it('keeps action required above the consent notice', async () => {
    const soon = new Date(Date.now() + 2 * 24 * 60 * 60 * 1000).toISOString();
    installFakeApi(
      signedIn({
        connections: [
          fakeConnection({
            consent_valid_until: soon,
            needs_user_action: true,
          }),
        ],
      }),
    );
    renderApp('/connections');
    const card = await screen.findByRole('region', { name: 'Fake Bank' });
    expect(
      within(card).queryByText(/^Consent for Fake Bank expires on/),
    ).not.toBeInTheDocument();
    expect(
      within(card).getByText('The bank wants to confirm it’s you.', {
        exact: false,
      }),
    ).toBeInTheDocument();
  });

  it('offers to connect a bank when there is none', async () => {
    installFakeApi(signedIn());
    renderApp('/connections');
    expect(
      await screen.findByRole('heading', { name: 'No bank connected yet' }),
    ).toBeInTheDocument();
    expect(
      screen.getAllByRole('button', { name: 'Connect a bank' }),
    ).toHaveLength(1);
  });

  it('says so when the server does not sync banks', async () => {
    installFakeApi(signedIn({ syncUnavailable: true }));
    renderApp('/connections');
    expect(
      await screen.findByText('Bank sync is off on this server'),
    ).toBeInTheDocument();
  });

  it('connects a bank directly, then starts its first sync', async () => {
    const user = userEvent.setup();
    const { state, requests } = installFakeApi(signedIn());
    renderApp('/connections');
    await user.click(
      await screen.findByRole('button', { name: 'Connect a bank' }),
    );
    const dialog = await screen.findByRole('dialog', {
      name: 'Connect a bank',
    });

    // Step one: the bank list, then its own flow on one click.
    expect(
      within(dialog).getByRole('button', { name: 'Fake Bank' }),
    ).toBeInTheDocument();
    expect(
      within(dialog).getByRole('button', { name: 'Enable Banking' }),
    ).toBeInTheDocument();
    await user.click(within(dialog).getByRole('button', { name: 'Fake Bank' }));
    expect(
      within(dialog).queryByRole('button', { name: 'Fake Bank' }),
    ).not.toBeInTheDocument();

    // Step two: the connector's flow.
    await user.click(within(dialog).getByRole('button', { name: 'Connect' }));
    expect(within(dialog).getByLabelText('Username')).toHaveFocus();
    expect(within(dialog).getAllByText('Fill in this field.')).toHaveLength(2);

    await user.type(within(dialog).getByLabelText('Username'), 'demo-user');
    expect(within(dialog).getByLabelText('Password')).toHaveAttribute(
      'type',
      'password',
    );
    await user.type(within(dialog).getByLabelText('Password'), 'demo-pass');
    await user.click(within(dialog).getByRole('button', { name: 'Connect' }));

    await waitFor(() => expect(state.connections).toHaveLength(1));
    expect(JSON.parse(state.credentials[0] ?? '')).toEqual({
      username: 'demo-user',
      password: 'demo-pass',
    });
    await waitFor(() =>
      expect(
        requests.some(
          (r) =>
            r.method === 'POST' &&
            r.path === `/connections/${state.connections[0]?.id}/sync`,
        ),
      ).toBe(true),
    );
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
    expect(
      await screen.findByRole('button', { name: 'Syncing…' }),
    ).toBeDisabled();
  });

  it('keeps the La Banque Postale setup open while its keypad is answered', async () => {
    const user = userEvent.setup();
    const stream = installFakeEventSource();
    const { state } = installFakeApi(signedIn({ connectors: [BANQUE_POSTALE] }));
    renderApp('/connections');
    await user.click(
      await screen.findByRole('button', { name: 'Connect a bank' }),
    );
    const dialog = await screen.findByRole('dialog', {
      name: 'Connect a bank',
    });
    await user.click(
      within(dialog).getByRole('button', { name: 'La Banque Postale' }),
    );
    await user.type(
      within(dialog).getByLabelText('Username'),
      'demo-customer',
    );
    await user.click(within(dialog).getByRole('button', { name: 'Connect' }));

    await waitFor(() => expect(state.connections).toHaveLength(1));
    // The setup does not close when the connection is created: it owns the
    // first sync, whose keypad is answered below, inside this same dialog.
    expect(
      screen.getByRole('dialog', { name: 'Connect a bank' }),
    ).toBeInTheDocument();
    await within(dialog).findByText('Signing in to La Banque Postale…');

    const connection = state.connections[0]!;
    const keypad: Challenge = {
      id: '00000000-0000-7000-8000-0000000000e3',
      connection_id: connection.id,
      kind: 'keypad',
      url: null,
      keypad: { keys: ['2', '7', '0', '4', '9', '1', '8', '5', '3', '6'], columns: 5 },
    };
    state.connections[0] = { ...connection, challenge: keypad };
    act(() => {
      stream.current().emit({ type: 'ready' });
      stream.current().emit({
        type: 'challenge_raised',
        connection_id: connection.id,
        challenge: keypad,
      });
    });

    // The keypad is asked here, not in the shared 2FA dialog.
    await within(dialog).findByRole('group', { name: 'Keypad' });
    expect(screen.getAllByRole('dialog')).toHaveLength(1);
    for (const digit of ['1', '2', '3', '4', '5', '6']) {
      await user.click(within(dialog).getByRole('button', { name: digit }));
    }
    await user.click(within(dialog).getByRole('button', { name: 'Send' }));
    await waitFor(() => expect(state.answers).toEqual(['508379']));
    // The setup stays open while the job runs to its end.
    expect(
      screen.getByRole('dialog', { name: 'Connect a bank' }),
    ).toBeInTheDocument();
  });

  it('never reuses the taps of an expired keypad on the next one', async () => {
    const user = userEvent.setup();
    const stream = installFakeEventSource();
    const { state } = installFakeApi(signedIn({ connectors: [BANQUE_POSTALE] }));
    renderApp('/connections');
    await user.click(
      await screen.findByRole('button', { name: 'Connect a bank' }),
    );
    const dialog = await screen.findByRole('dialog', {
      name: 'Connect a bank',
    });
    await user.click(
      within(dialog).getByRole('button', { name: 'La Banque Postale' }),
    );
    await user.type(
      within(dialog).getByLabelText('Username'),
      'demo-customer',
    );
    await user.click(within(dialog).getByRole('button', { name: 'Connect' }));
    await waitFor(() => expect(state.connections).toHaveLength(1));

    const connection = state.connections[0]!;
    const first: Challenge = {
      id: '00000000-0000-7000-8000-0000000000e3',
      connection_id: connection.id,
      kind: 'keypad',
      url: null,
      keypad: { keys: ['2', '7', '0', '4', '9', '1', '8', '5', '3', '6'], columns: 5 },
    };
    state.connections[0] = { ...connection, challenge: first };
    act(() => {
      stream.current().emit({ type: 'ready' });
      stream.current().emit({
        type: 'challenge_raised',
        connection_id: connection.id,
        challenge: first,
      });
    });
    await within(dialog).findByRole('group', { name: 'Keypad' });
    for (const digit of ['1', '2', '3', '4', '5', '6']) {
      await user.click(within(dialog).getByRole('button', { name: digit }));
    }
    expect(within(dialog).getByText('6 of 6 tapped')).toBeInTheDocument();

    // The check expires, then the bank asks again on a newly shuffled keypad.
    state.connections[0] = {
      ...connection,
      challenge: null,
      needs_user_action: true,
    };
    act(() => {
      stream.current().emit({
        type: 'challenge_expired',
        connection_id: connection.id,
        challenge_id: first.id,
      });
    });
    const second: Challenge = {
      id: '00000000-0000-7000-8000-0000000000e4',
      connection_id: connection.id,
      kind: 'keypad',
      url: null,
      keypad: { keys: ['9', '8', '7', '6', '5', '4', '3', '2', '1', '0'], columns: 5 },
    };
    state.connections[0] = { ...connection, challenge: second };
    act(() => {
      stream.current().emit({
        type: 'challenge_raised',
        connection_id: connection.id,
        challenge: second,
      });
    });

    // Nothing of the expired answer survives: the old positions would click a
    // wrong code on the new layout, and the bank would count a failed attempt.
    expect(await within(dialog).findByText('0 of 6 tapped')).toBeInTheDocument();
    expect(within(dialog).getByRole('button', { name: 'Send' })).toBeDisabled();

    // The taps sent now are the new layout's: 9,8,7,6,5,4 are indexes 0..5.
    for (const digit of ['9', '8', '7', '6', '5', '4']) {
      await user.click(within(dialog).getByRole('button', { name: digit }));
    }
    await user.click(within(dialog).getByRole('button', { name: 'Send' }));
    await waitFor(() => expect(state.answers).toEqual(['012345']));
  });

  it('starts a directly replaced keypad with no taps either', async () => {
    const user = userEvent.setup();
    const stream = installFakeEventSource();
    const { state } = installFakeApi(signedIn({ connectors: [BANQUE_POSTALE] }));
    renderApp('/connections');
    await user.click(
      await screen.findByRole('button', { name: 'Connect a bank' }),
    );
    const dialog = await screen.findByRole('dialog', {
      name: 'Connect a bank',
    });
    await user.click(
      within(dialog).getByRole('button', { name: 'La Banque Postale' }),
    );
    await user.type(
      within(dialog).getByLabelText('Username'),
      'demo-customer',
    );
    await user.click(within(dialog).getByRole('button', { name: 'Connect' }));
    await waitFor(() => expect(state.connections).toHaveLength(1));

    const connection = state.connections[0]!;
    const first: Challenge = {
      id: '00000000-0000-7000-8000-0000000000e3',
      connection_id: connection.id,
      kind: 'keypad',
      url: null,
      keypad: { keys: ['2', '7', '0', '4', '9', '1', '8', '5', '3', '6'], columns: 5 },
    };
    state.connections[0] = { ...connection, challenge: first };
    act(() => {
      stream.current().emit({ type: 'ready' });
      stream.current().emit({
        type: 'challenge_raised',
        connection_id: connection.id,
        challenge: first,
      });
    });
    await within(dialog).findByRole('group', { name: 'Keypad' });
    for (const digit of ['1', '2', '3', '4', '5', '6']) {
      await user.click(within(dialog).getByRole('button', { name: digit }));
    }
    expect(within(dialog).getByText('6 of 6 tapped')).toBeInTheDocument();

    // The next check replaces this one in the cache, with no intermediate
    // render where no challenge waits: the state must still start empty.
    const second: Challenge = {
      ...first,
      id: '00000000-0000-7000-8000-0000000000e4',
      keypad: { keys: ['9', '8', '7', '6', '5', '4', '3', '2', '1', '0'], columns: 5 },
    };
    state.connections[0] = { ...connection, challenge: second };
    act(() => {
      stream.current().emit({
        type: 'challenge_raised',
        connection_id: connection.id,
        challenge: second,
      });
    });

    expect(await within(dialog).findByText('0 of 6 tapped')).toBeInTheDocument();
    expect(within(dialog).getByRole('button', { name: 'Send' })).toBeDisabled();
  });

  it('walks back from the bank flow to the list', async () => {
    const user = userEvent.setup();
    installFakeApi(signedIn());
    renderApp('/connections');
    await user.click(
      await screen.findByRole('button', { name: 'Connect a bank' }),
    );
    const dialog = await screen.findByRole('dialog', {
      name: 'Connect a bank',
    });
    await user.click(within(dialog).getByRole('button', { name: 'Fake Bank' }));
    // Focus follows the step: into the flow's first field...
    expect(within(dialog).getByLabelText('Username')).toHaveFocus();
    await user.click(
      within(dialog).getByRole('button', { name: 'Choose another bank' }),
    );
    // ...and back to the list when the flow is left.
    expect(
      within(dialog).getByRole('button', { name: 'Fake Bank' }),
    ).toHaveFocus();
    expect(
      within(dialog).getByRole('button', { name: 'Fake Bank' }),
    ).toBeInTheDocument();
  });

  it('connects through the Enable Banking flow', async () => {
    const user = userEvent.setup();
    const { state } = installFakeApi(signedIn());
    renderApp('/connections');
    await user.click(
      await screen.findByRole('button', { name: 'Connect a bank' }),
    );
    const dialog = await screen.findByRole('dialog', {
      name: 'Connect a bank',
    });
    await user.click(
      within(dialog).getByRole('button', { name: 'Enable Banking' }),
    );
    await user.type(
      within(dialog).getByLabelText('Application ID'),
      'fake-application',
    );
    await user.type(
      within(dialog).getByLabelText('Application name'),
      'Fake application',
    );

    // The bank fields stay hidden until the list loads or the member asks
    // to type them.
    await user.click(
      within(dialog).getByRole('button', { name: 'Enter the bank by hand' }),
    );

    // The bank fields name the ASPSP, not the Enable Banking application.
    expect(
      within(dialog).getByText(/not the Enable Banking application/),
    ).toBeInTheDocument();
    expect(
      within(dialog).getByRole('link', {
        name: 'See the banks Enable Banking supports',
      }),
    ).toHaveAttribute(
      'href',
      'https://enablebanking.com/docs/api/reference/#get-list-of-aspsps',
    );
    await user.type(
      within(dialog).getByLabelText('Bank name'),
      'Fake Regional Bank',
    );
    await user.type(within(dialog).getByLabelText('Bank country'), 'FR');
    expect(
      within(dialog).getByText('Two-letter country code, such as FR or DE.'),
    ).toBeInTheDocument();

    const key = within(dialog).getByLabelText('Private key');
    expect(key.tagName).toBe('TEXTAREA');
    expect(key).not.toBeVisible();
    await user.click(
      within(dialog).getByRole('button', { name: 'Paste the key instead' }),
    );
    expect(key).toBeVisible();
    await user.type(key, 'not a real key');
    await user.click(within(dialog).getByRole('button', { name: 'Connect' }));
    await waitFor(() =>
      expect(state.connections[0]?.connector_id).toBe('enable-banking'),
    );
  });

  it('loads the banks of the Enable Banking application and picks them', async () => {
    const user = userEvent.setup();
    const { state, requests } = installFakeApi(signedIn());
    renderApp('/connections');
    await user.click(
      await screen.findByRole('button', { name: 'Connect a bank' }),
    );
    const dialog = await screen.findByRole('dialog', {
      name: 'Connect a bank',
    });
    await user.click(
      within(dialog).getByRole('button', { name: 'Enable Banking' }),
    );
    await user.type(
      within(dialog).getByLabelText('Application ID'),
      'fake-application',
    );
    await user.type(
      within(dialog).getByLabelText('Application name'),
      'Fake application',
    );
    // The bank fields stay hidden, and Connect cannot submit without them.
    expect(
      within(dialog).queryByLabelText('Bank name'),
    ).not.toBeInTheDocument();
    expect(
      within(dialog).getByRole('button', { name: 'Connect' }),
    ).toBeDisabled();
    await user.click(
      within(dialog).getByRole('button', { name: 'Paste the key instead' }),
    );
    await user.type(
      within(dialog).getByLabelText('Private key'),
      'not a real key',
    );

    // No click: the list loads once the application and its key are known.
    const country = await within(dialog).findByLabelText('Bank country');
    expect(country.tagName).toBe('SELECT');
    await user.selectOptions(country, 'FR');
    const bank = within(dialog).getByLabelText('Bank name');
    expect(bank.tagName).toBe('SELECT');
    await user.selectOptions(bank, 'Fake Regional Bank');
    expect(
      within(dialog).getByRole('button', { name: 'Enter the bank by hand' }),
    ).toBeInTheDocument();
    expect(
      within(dialog).getByRole('button', { name: 'Connect' }),
    ).toBeEnabled();

    await user.click(within(dialog).getByRole('button', { name: 'Connect' }));
    await waitFor(() =>
      expect(state.connections[0]?.connector_id).toBe('enable-banking'),
    );
    expect(JSON.parse(state.applicationCredentials[0] ?? '')).toEqual({
      application_id: 'fake-application',
      private_key: 'not a real key',
    });
    expect(JSON.parse(state.credentials[0] ?? '')).toEqual({
      aspsp_name: 'Fake Regional Bank',
      aspsp_country: 'FR',
    });
    const lookup = requests.find(
      (request) => request.path === '/connectors/enable-banking/aspsps',
    );
    expect(lookup?.body).toEqual({
      credential: JSON.stringify({
        application_id: 'fake-application',
        private_key: 'not a real key',
      }),
    });
  });

  it('reuses a stored Enable Banking application', async () => {
    const user = userEvent.setup();
    const application = {
      id: '00000000-0000-7000-8000-0000000000a1',
      connector_id: 'enable-banking',
      name: 'Family application',
      created_at: '2026-01-01T00:00:00.000000Z',
    };
    const { state, requests } = installFakeApi(
      signedIn({ applications: [application] }),
    );
    renderApp('/connections');
    await user.click(
      await screen.findByRole('button', { name: 'Connect a bank' }),
    );
    const dialog = await screen.findByRole('dialog', {
      name: 'Connect a bank',
    });
    await user.click(
      within(dialog).getByRole('button', { name: 'Enable Banking' }),
    );
    // The stored key stays sealed: only its application is chosen.
    await waitFor(() =>
      expect(within(dialog).getByLabelText('Application')).toHaveValue(
        application.id,
      ),
    );
    expect(
      within(dialog).queryByLabelText('Application ID'),
    ).not.toBeInTheDocument();

    const country = await within(dialog).findByLabelText('Bank country');
    await user.selectOptions(country, 'FR');
    await user.selectOptions(
      within(dialog).getByLabelText('Bank name'),
      'Fake Regional Bank',
    );
    await user.click(within(dialog).getByRole('button', { name: 'Connect' }));
    await waitFor(() =>
      expect(state.connections[0]?.connector_id).toBe('enable-banking'),
    );
    expect(state.connections[0]?.application_id).toBe(application.id);
    expect(JSON.parse(state.credentials[0] ?? '')).toEqual({
      aspsp_name: 'Fake Regional Bank',
      aspsp_country: 'FR',
    });
    expect(
      requests.some(
        (request) =>
          request.path === `/bank-applications/${application.id}/aspsps`,
      ),
    ).toBe(true);
  });

  it('groups connections that share an application', async () => {
    const application = {
      id: '00000000-0000-7000-8000-0000000000a1',
      connector_id: 'enable-banking',
      name: 'Family application',
      created_at: '2026-01-01T00:00:00.000000Z',
    };
    installFakeApi(
      signedIn({
        applications: [application],
        connections: [
          fakeConnection({
            id: '00000000-0000-7000-8000-0000000000c1',
            connector_id: 'enable-banking',
            application_id: application.id,
            source: 'enable_banking',
          }),
          fakeConnection({
            id: '00000000-0000-7000-8000-0000000000c2',
            connector_id: 'enable-banking',
            application_id: application.id,
            source: 'enable_banking',
          }),
        ],
      }),
    );
    renderApp('/connections');
    expect(
      await screen.findByRole('heading', { name: 'Family application' }),
    ).toBeInTheDocument();
    expect(
      await screen.findAllByRole('region', { name: 'Enable Banking' }),
    ).toHaveLength(2);
  });

  it('replaces an application key with its impact stated', async () => {
    const user = userEvent.setup();
    const application = {
      id: '00000000-0000-7000-8000-0000000000a1',
      connector_id: 'enable-banking',
      name: 'Family application',
      created_at: '2026-01-01T00:00:00.000000Z',
    };
    const { state } = installFakeApi(
      signedIn({
        applications: [application],
        connections: [
          fakeConnection({
            connector_id: 'enable-banking',
            application_id: application.id,
            source: 'enable_banking',
          }),
        ],
      }),
    );
    renderApp('/connections');
    await user.click(
      await screen.findByRole('button', { name: 'Manage applications' }),
    );
    const dialog = await screen.findByRole('dialog', {
      name: 'Bank applications',
    });
    await user.click(
      within(dialog).getByRole('button', { name: 'Replace key' }),
    );
    expect(
      within(dialog).getByText(
        /Every connection using this application is sealed again/,
      ),
    ).toBeInTheDocument();
    await user.type(
      within(dialog).getByLabelText('Application ID'),
      'rotated-application',
    );
    await user.click(
      within(dialog).getByRole('button', { name: 'Paste the key instead' }),
    );
    await user.type(
      within(dialog).getByLabelText('Private key'),
      'new-not-a-real-key',
    );
    await user.click(
      within(dialog).getByRole('button', { name: 'Save the new key' }),
    );
    await waitFor(() =>
      expect(state.applicationCredentials).toHaveLength(1),
    );
    expect(JSON.parse(state.applicationCredentials[0] ?? '')).toEqual({
      application_id: 'rotated-application',
      private_key: 'new-not-a-real-key',
    });
  });

  it('blocks deleting an application that connections use', async () => {
    const user = userEvent.setup();
    const application = {
      id: '00000000-0000-7000-8000-0000000000a1',
      connector_id: 'enable-banking',
      name: 'Family application',
      created_at: '2026-01-01T00:00:00.000000Z',
    };
    installFakeApi(
      signedIn({
        applications: [application],
        connections: [
          fakeConnection({
            connector_id: 'enable-banking',
            application_id: application.id,
            source: 'enable_banking',
          }),
        ],
      }),
    );
    renderApp('/connections');
    await user.click(
      await screen.findByRole('button', { name: 'Manage applications' }),
    );
    const dialog = await screen.findByRole('dialog', {
      name: 'Bank applications',
    });
    expect(
      within(dialog).getByRole('button', { name: 'Delete' }),
    ).toBeDisabled();
    expect(
      within(dialog).getByText(/In use by 1 connection/),
    ).toBeInTheDocument();
  });

  it('deletes an application no connection uses', async () => {
    const user = userEvent.setup();
    const application = {
      id: '00000000-0000-7000-8000-0000000000a1',
      connector_id: 'enable-banking',
      name: 'Family application',
      created_at: '2026-01-01T00:00:00.000000Z',
    };
    const { state } = installFakeApi(signedIn({ applications: [application] }));
    renderApp('/connections');
    await user.click(
      await screen.findByRole('button', { name: 'Manage applications' }),
    );
    const dialog = await screen.findByRole('dialog', {
      name: 'Bank applications',
    });
    await user.click(within(dialog).getByRole('button', { name: 'Delete' }));
    await user.click(
      within(dialog).getByRole('button', { name: 'Delete the application' }),
    );
    await waitFor(() => expect(state.applications).toHaveLength(0));
  });

  it('retries the bank list when the application changes after a failure', async () => {
    const user = userEvent.setup();
    installFakeApi(signedIn());
    renderApp('/connections');
    await user.click(
      await screen.findByRole('button', { name: 'Connect a bank' }),
    );
    const dialog = await screen.findByRole('dialog', {
      name: 'Connect a bank',
    });
    await user.click(
      within(dialog).getByRole('button', { name: 'Enable Banking' }),
    );
    const application = within(dialog).getByLabelText('Application ID');
    await user.type(application, 'broken-application');
    await user.click(
      within(dialog).getByRole('button', { name: 'Paste the key instead' }),
    );
    await user.type(
      within(dialog).getByLabelText('Private key'),
      'not a real key',
    );
    expect(
      await within(dialog).findByText('The bank list couldn’t be loaded'),
    ).toBeInTheDocument();
    // The fields are shown for manual entry.
    expect(within(dialog).getByLabelText('Bank name').tagName).toBe('INPUT');

    await user.clear(application);
    await user.type(application, 'fake-application');
    // A new application starts over: the list loads without a click.
    const country = await within(dialog).findByRole('combobox', {
      name: 'Bank country',
    });
    expect(country).toBeInTheDocument();
    await waitFor(() =>
      expect(
        within(dialog).queryByText('The bank list couldn’t be loaded'),
      ).not.toBeInTheDocument(),
    );
  });

  it('falls back to typing when the application has no bank', async () => {
    const user = userEvent.setup();
    installFakeApi(signedIn());
    renderApp('/connections');
    await user.click(
      await screen.findByRole('button', { name: 'Connect a bank' }),
    );
    const dialog = await screen.findByRole('dialog', {
      name: 'Connect a bank',
    });
    await user.click(
      within(dialog).getByRole('button', { name: 'Enable Banking' }),
    );
    await user.type(
      within(dialog).getByLabelText('Application ID'),
      'empty-application',
    );
    await user.click(
      within(dialog).getByRole('button', { name: 'Paste the key instead' }),
    );
    await user.type(
      within(dialog).getByLabelText('Private key'),
      'not a real key',
    );
    const bank = await within(dialog).findByLabelText('Bank name');
    expect(bank.tagName).toBe('INPUT');
    // No empty dropdown to get lost in.
    expect(
      within(dialog).queryByRole('button', { name: 'Choose from the list' }),
    ).not.toBeInTheDocument();
    expect(
      within(dialog).getByRole('button', { name: 'Load the bank list' }),
    ).toBeInTheDocument();
  });

  it('reads a chosen PEM file and reuses the stored application', async () => {
    const user = userEvent.setup();
    const { state } = installFakeApi(signedIn());
    renderApp('/connections');
    await user.click(
      await screen.findByRole('button', { name: 'Connect a bank' }),
    );
    let dialog = await screen.findByRole('dialog', {
      name: 'Connect a bank',
    });
    await user.click(
      within(dialog).getByRole('button', { name: 'Enable Banking' }),
    );
    await user.type(
      within(dialog).getByLabelText('Application ID'),
      'fake-application',
    );
    await user.type(
      within(dialog).getByLabelText('Application name'),
      'Fake application',
    );
    await user.click(
      within(dialog).getByRole('button', { name: 'Enter the bank by hand' }),
    );
    await user.type(
      within(dialog).getByLabelText('Bank name'),
      'Fake Regional Bank',
    );
    await user.type(within(dialog).getByLabelText('Bank country'), 'FR');

    const pem =
      '-----BEGIN PRIVATE KEY-----\nfake-key-material\n-----END PRIVATE KEY-----\n';
    const file = new File([pem], 'fake-application.pem', {
      type: 'application/x-pem-file',
    });
    const picker = dialog.querySelector<HTMLInputElement>('input[type="file"]');
    expect(picker).not.toBeNull();
    await user.upload(picker!, file);
    const key = within(dialog).getByLabelText('Private key');
    await waitFor(() => expect(key).toHaveValue(pem));
    expect(key).not.toBeVisible();
    expect(
      within(dialog).getByText('fake-application.pem'),
    ).toBeInTheDocument();

    await user.click(within(dialog).getByRole('button', { name: 'Connect' }));
    await waitFor(() =>
      expect(state.connections[0]?.connector_id).toBe('enable-banking'),
    );
    expect(state.connections[0]?.application_id).toBeDefined();
    expect(JSON.parse(state.applicationCredentials[0] ?? '')).toEqual({
      application_id: 'fake-application',
      private_key: pem,
    });
    expect(JSON.parse(state.credentials[0] ?? '')).toEqual({
      aspsp_name: 'Fake Regional Bank',
      aspsp_country: 'FR',
    });

    // The stored application is reused: reopening hides its key, which stays
    // sealed on the server.
    await user.click(screen.getByRole('button', { name: 'Connect a bank' }));
    dialog = await screen.findByRole('dialog', { name: 'Connect a bank' });
    await user.click(
      within(dialog).getByRole('button', { name: 'Enable Banking' }),
    );
    expect(within(dialog).queryByLabelText('Private key')).not.toBeInTheDocument();
    expect(within(dialog).getByLabelText('Application')).toHaveValue(
      state.applications[0]?.id,
    );
  });

  it('reports an empty or unreadable PEM file', async () => {
    const user = userEvent.setup();
    installFakeApi(signedIn());
    renderApp('/connections');
    await user.click(
      await screen.findByRole('button', { name: 'Connect a bank' }),
    );
    const dialog = await screen.findByRole('dialog', {
      name: 'Connect a bank',
    });
    await user.click(
      within(dialog).getByRole('button', { name: 'Enable Banking' }),
    );
    const picker = dialog.querySelector<HTMLInputElement>('input[type="file"]');
    expect(picker).not.toBeNull();
    const key = within(dialog).getByLabelText('Private key');

    await user.upload(
      picker!,
      new File(['  \n'], 'empty.pem', { type: 'text/plain' }),
    );
    expect(
      await within(dialog).findByText(
        'This file is empty. Choose another one or paste the key.',
      ),
    ).toBeInTheDocument();
    expect(key).toHaveValue('');
    // A failed read opens the paste field so the member can recover.
    expect(key).toBeVisible();
    expect(
      within(dialog).getByRole('button', { name: 'Hide the key text field' }),
    ).toBeInTheDocument();

    const unreadable = new File(['not a key'], 'broken.pem', {
      type: 'text/plain',
    });
    Object.defineProperty(unreadable, 'text', {
      value: () => Promise.reject(new Error('unreadable')),
    });
    await user.upload(picker!, unreadable);
    expect(
      await within(dialog).findByText(
        'This file couldn’t be read. Choose another one or paste the key.',
      ),
    ).toBeInTheDocument();
    expect(key).toHaveValue('');
  });

  it('offers only the connectors the server lists', async () => {
    const user = userEvent.setup();
    const initial = signedIn();
    installFakeApi({
      ...initial,
      connectors: initial.connectors.filter((c) => c.id !== 'enable-banking'),
    });
    renderApp('/connections');
    await user.click(
      await screen.findByRole('button', { name: 'Connect a bank' }),
    );
    const dialog = await screen.findByRole('dialog');
    expect(
      within(dialog).queryByRole('button', { name: 'Enable Banking' }),
    ).not.toBeInTheDocument();
    expect(
      within(dialog).getByRole('button', { name: 'Fake Bank' }),
    ).toBeInTheDocument();
    expect(
      within(dialog).queryByRole('button', { name: 'Connect' }),
    ).not.toBeInTheDocument();
  });

  it('chooses the source and the schedule in the bank settings', async () => {
    const user = userEvent.setup();
    const eb = fakeConnection({
      id: '00000000-0000-7000-8000-0000000000c2',
      connector_id: 'enable-banking',
      source: 'enable_banking',
    });
    const { state } = installFakeApi(
      signedIn({ connections: [fakeConnection(), eb] }),
    );
    renderApp('/connections');
    const card = await screen.findByRole('region', { name: 'Fake Bank' });
    await user.click(
      within(card).getByRole('button', { name: 'More actions for Fake Bank' }),
    );
    await user.click(await screen.findByRole('menuitem', { name: 'Settings' }));
    const dialog = await screen.findByRole('dialog', {
      name: 'Fake Bank settings',
    });
    await user.click(
      within(dialog).getByRole('radio', { name: 'Enable Banking' }),
    );
    await user.selectOptions(
      within(dialog).getByLabelText('Automatic sync'),
      'Every day',
    );
    await user.click(within(dialog).getByRole('button', { name: 'Save' }));
    await waitFor(() =>
      expect(screen.queryByRole('dialog')).not.toBeInTheDocument(),
    );
    expect(state.connections[0]?.source).toBe('enable_banking');
    expect(state.connections[0]?.schedule?.interval_seconds).toBe(86400);
    expect(
      await within(card).findByText(
        'Fake Bank now syncs through Enable Banking. Change it in the bank’s settings.',
      ),
    ).toBeInTheDocument();

    // An Enable Banking connection has no source to choose.
    const ebCard = screen.getByRole('region', { name: 'Enable Banking' });
    await user.click(
      within(ebCard).getByRole('button', {
        name: 'More actions for Enable Banking',
      }),
    );
    await user.click(await screen.findByRole('menuitem', { name: 'Settings' }));
    const ebDialog = await screen.findByRole('dialog', {
      name: 'Enable Banking settings',
    });
    expect(within(ebDialog).queryByRole('radio')).not.toBeInTheDocument();
  });

  it('explains a refused source switch', async () => {
    const user = userEvent.setup();
    installFakeApi(signedIn({ connections: [fakeConnection()] }));
    renderApp('/connections');
    const card = await screen.findByRole('region', { name: 'Fake Bank' });
    await user.click(
      within(card).getByRole('button', { name: 'More actions for Fake Bank' }),
    );
    await user.click(await screen.findByRole('menuitem', { name: 'Settings' }));
    const dialog = await screen.findByRole('dialog');
    await user.click(
      within(dialog).getByRole('radio', { name: 'Enable Banking' }),
    );
    await user.click(within(dialog).getByRole('button', { name: 'Save' }));
    expect(
      await within(dialog).findByText(
        'Connect Enable Banking first, then switch this bank to it.',
      ),
    ).toBeInTheDocument();
  });

  it('disconnects a bank after asking', async () => {
    const user = userEvent.setup();
    const { state } = installFakeApi(
      signedIn({ connections: [fakeConnection()] }),
    );
    renderApp('/connections');
    const card = await screen.findByRole('region', { name: 'Fake Bank' });
    await user.click(
      within(card).getByRole('button', { name: 'More actions for Fake Bank' }),
    );
    await user.click(
      await screen.findByRole('menuitem', { name: 'Disconnect' }),
    );
    const confirm = await screen.findByRole('alertdialog', {
      name: 'Disconnect Fake Bank?',
    });
    await user.click(
      within(confirm).getByRole('button', { name: 'Disconnect' }),
    );
    await waitFor(() => expect(state.connections).toHaveLength(0));
    expect(await screen.findByText('Bank disconnected.')).toBeInTheDocument();
  });
});

describe('banners', () => {
  it('asks for action and resumes the sync from the card', async () => {
    const user = userEvent.setup();
    const { requests } = installFakeApi(
      signedIn({
        connections: [
          fakeConnection({
            needs_user_action: true,
            active_job: {
              id: '00000000-0000-7000-8000-0000000000j1',
              connection_id: CONNECTION.id,
              status: 'needs_user_action',
              trigger: 'scheduled',
              attempts: 1,
              created_at: '2026-11-10T10:00:00.000000Z',
              finished_at: null,
            },
          }),
        ],
      }),
    );
    renderApp('/connections');
    const card = await screen.findByRole('region', { name: 'Fake Bank' });
    expect(within(card).getByText('Fake Bank needs you')).toBeInTheDocument();
    expect(within(card).getByText('Action required')).toBeInTheDocument();
    await user.click(within(card).getByRole('button', { name: 'Sync now' }));
    await waitFor(() =>
      expect(
        requests.filter((r) => r.path === `/connections/${CONNECTION.id}/sync`),
      ).toHaveLength(1),
    );
    await waitFor(() =>
      expect(
        within(card).queryByText('Fake Bank needs you'),
      ).not.toBeInTheDocument(),
    );
  });

  it('shows a banner on other screens that leads to Banks', async () => {
    const user = userEvent.setup();
    const { router } = (() => {
      installFakeApi(
        signedIn({
          connections: [fakeConnection({ needs_user_action: true })],
        }),
      );
      return renderApp('/');
    })();
    const link = await screen.findByRole('link', { name: 'Open Banks' });
    expect(
      screen.getByText('Fake Bank needs you to sync it'),
    ).toBeInTheDocument();
    await user.click(link);
    await waitFor(() =>
      expect(router.state.location.pathname).toBe('/connections'),
    );
    // The Banks screen shows its own banners, not the shell's.
    expect(
      screen.queryByRole('link', { name: 'Open Banks' }),
    ).not.toBeInTheDocument();
  });

  it('proposes Enable Banking and switches only when asked', async () => {
    const user = userEvent.setup();
    const eb = fakeConnection({
      id: '00000000-0000-7000-8000-0000000000c2',
      connector_id: 'enable-banking',
      source: 'enable_banking',
    });
    const { state } = installFakeApi(
      signedIn({
        connections: [
          fakeConnection({
            proposal: { offer: 'switch', broken_since: '2026-11-09T00:00:00Z' },
          }),
          eb,
        ],
      }),
    );
    renderApp('/connections');
    const card = await screen.findByRole('region', { name: 'Fake Bank' });
    expect(
      within(card).getByText('Fake Bank’s direct connection is broken'),
    ).toBeInTheDocument();
    expect(state.connections[0]?.source).toBe('direct');
    await user.click(
      within(card).getByRole('button', { name: 'Switch to Enable Banking' }),
    );
    await waitFor(() =>
      expect(state.connections[0]?.source).toBe('enable_banking'),
    );
    await waitFor(() =>
      expect(
        within(card).queryByText('Fake Bank’s direct connection is broken'),
      ).not.toBeInTheDocument(),
    );
  });

  it('dismisses the proposal, or sets up Enable Banking first', async () => {
    const user = userEvent.setup();
    const { state } = installFakeApi(
      signedIn({
        connections: [
          fakeConnection({
            proposal: { offer: 'set_up', broken_since: '2026-11-09T00:00:00Z' },
          }),
        ],
      }),
    );
    renderApp('/connections');
    const card = await screen.findByRole('region', { name: 'Fake Bank' });
    await user.click(
      within(card).getByRole('button', { name: 'Connect Enable Banking' }),
    );
    const dialog = await screen.findByRole('dialog', {
      name: 'Connect a bank',
    });
    // The banner chose the bank: the dialog opens on its flow, not the list.
    expect(
      within(dialog).queryByRole('button', { name: 'Enable Banking' }),
    ).not.toBeInTheDocument();
    expect(
      within(dialog).getByLabelText('Application ID'),
    ).toBeInTheDocument();
    await user.click(within(dialog).getByRole('button', { name: 'Cancel' }));

    await user.click(within(card).getByRole('button', { name: 'Not now' }));
    await waitFor(() => expect(state.connections[0]?.proposal).toBeNull());
    await waitFor(() =>
      expect(
        within(card).queryByText('Fake Bank’s direct connection is broken'),
      ).not.toBeInTheDocument(),
    );
    expect(state.connections[0]?.source).toBe('direct');
  });
});

describe('2FA dialog', () => {
  it('opens on a challenge event and sends the code', async () => {
    const user = userEvent.setup();
    const stream = installFakeEventSource();
    const { state } = installFakeApi(
      signedIn({ connections: [fakeConnection()] }),
    );
    renderApp('/');
    await screen.findByRole('heading', { name: 'Overview' });
    await waitFor(() => stream.current());
    expect(stream.current().url).toMatch(/\/api\/v1\/events$/);

    // The engine raises a challenge: the dialog opens from the event alone.
    state.connections[0] = { ...state.connections[0]!, challenge: OTP };
    act(() => {
      stream.current().emit({ type: 'ready' });
      stream.current().emit({
        type: 'challenge_raised',
        connection_id: CONNECTION.id,
        challenge: OTP,
      });
    });
    const dialog = await screen.findByRole('dialog', {
      name: 'Fake Bank asks for a security check',
    });
    const code = within(dialog).getByLabelText('Code');
    expect(code).toHaveFocus();
    expect(code).toHaveAttribute('autocomplete', 'one-time-code');

    await user.click(within(dialog).getByRole('button', { name: 'Send' }));
    expect(within(dialog).getByText('Enter the code.')).toBeInTheDocument();
    await user.type(code, '123456');
    await user.click(within(dialog).getByRole('button', { name: 'Send' }));
    await waitFor(() => expect(state.answers).toEqual(['123456']));
    await waitFor(() =>
      expect(screen.queryByRole('dialog')).not.toBeInTheDocument(),
    );
    expect(
      await screen.findByText('Sent to Fake Bank. The sync goes on.'),
    ).toBeInTheDocument();
  });

  it('shows the bank keypad and sends the clicked positions', async () => {
    const user = userEvent.setup();
    const keypad: Challenge = {
      id: '00000000-0000-7000-8000-0000000000e2',
      connection_id: CONNECTION.id,
      kind: 'keypad',
      url: null,
      keypad: {
        keys: ['2', '7', '0', '4', '9', '1', '8', '5', '3', '6'],
        columns: 5,
      },
    };
    const { state } = installFakeApi(
      signedIn({ connections: [fakeConnection({ challenge: keypad })] }),
    );
    renderApp('/connections');
    const dialog = await screen.findByRole('dialog', {
      name: 'Fake Bank asks for a security check',
    });
    const send = within(dialog).getByRole('button', { name: 'Send' });
    expect(send).toBeDisabled();
    // Type 1-2-3-4-5-6 on that shuffled keypad: the positions are
    // 5, 0, 8, 3, 7, 9, and only those travel to the server.
    for (const digit of ['1', '2', '3', '4', '5', '6']) {
      await user.click(within(dialog).getByRole('button', { name: digit }));
    }
    expect(send).toBeEnabled();
    await user.click(send);
    await waitFor(() => expect(state.answers).toEqual(['508379']));
  });

  it('closes on expiry and asks for action', async () => {
    const stream = installFakeEventSource();
    const { state } = installFakeApi(
      signedIn({ connections: [fakeConnection({ challenge: OTP })] }),
    );
    renderApp('/connections');
    // A challenge already waiting on load opens the dialog too.
    await screen.findByRole('dialog', {
      name: 'Fake Bank asks for a security check',
    });

    state.connections[0] = {
      ...state.connections[0]!,
      challenge: null,
      needs_user_action: true,
    };
    act(() => {
      stream.current().emit({
        type: 'challenge_expired',
        connection_id: CONNECTION.id,
        challenge_id: OTP.id,
      });
      stream.current().emit({
        type: 'needs_user_action',
        connection_id: CONNECTION.id,
        job_id: '00000000-0000-7000-8000-0000000000j1',
        reason: 'challenge_expired',
      });
    });
    await waitFor(() =>
      expect(screen.queryByRole('dialog')).not.toBeInTheDocument(),
    );
    expect(await screen.findByText('Fake Bank needs you')).toBeInTheDocument();
  });

  it('can be put aside and opened again from the card', async () => {
    const user = userEvent.setup();
    installFakeApi(
      signedIn({ connections: [fakeConnection({ challenge: OTP })] }),
    );
    renderApp('/connections');
    const dialog = await screen.findByRole('dialog');
    await user.click(within(dialog).getByRole('button', { name: 'Later' }));
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
    const card = screen.getByRole('region', { name: 'Fake Bank' });
    await user.click(
      within(card).getByRole('button', { name: 'Answer the check' }),
    );
    expect(await screen.findByRole('dialog')).toBeInTheDocument();
  });

  it('asks app approvals and consent pages for the right answer', async () => {
    const user = userEvent.setup();
    const { state } = installFakeApi(
      signedIn({
        connections: [
          fakeConnection({
            challenge: { ...OTP, kind: 'app_approval' },
          }),
        ],
      }),
    );
    renderApp('/connections');
    let dialog = await screen.findByRole('dialog');
    expect(within(dialog).queryByRole('textbox')).not.toBeInTheDocument();
    await user.click(
      within(dialog).getByRole('button', { name: 'I approved it' }),
    );
    await waitFor(() => expect(state.answers).toEqual(['']));

    state.connections[0] = {
      ...state.connections[0]!,
      challenge: {
        ...OTP,
        id: '00000000-0000-7000-8000-0000000000e2',
        kind: 'redirect',
        url: 'https://bank.example/consent',
      },
    };
    await user.click(screen.getByRole('button', { name: 'Sync now' }));
    dialog = await screen.findByRole('dialog');
    const link = within(dialog).getByRole('link', {
      name: 'Open Fake Bank’s page',
    });
    expect(link).toHaveAttribute('href', 'https://bank.example/consent');
    expect(link).toHaveAttribute('target', '_blank');
    expect(link).toHaveAttribute('rel', 'noreferrer noopener');
    await user.type(
      within(dialog).getByLabelText('Address you were sent back to'),
      'https://solde.example/callback?state=fake',
    );
    await user.click(within(dialog).getByRole('button', { name: 'Send' }));
    await waitFor(() =>
      expect(state.answers.at(-1)).toBe(
        'https://solde.example/callback?state=fake',
      ),
    );
  });

  it('tells an expired challenge apart', async () => {
    const user = userEvent.setup();
    const { state } = installFakeApi(
      signedIn({ connections: [fakeConnection({ challenge: OTP })] }),
    );
    renderApp('/connections');
    const dialog = await screen.findByRole('dialog');
    // The bank gave up in the meantime.
    state.connections[0] = { ...state.connections[0]!, challenge: null };
    await user.type(within(dialog).getByLabelText('Code'), '000000');
    await user.click(within(dialog).getByRole('button', { name: 'Send' }));
    expect(
      await within(dialog).findByText(
        'This check isn’t waiting anymore. Sync again to get a new one.',
      ),
    ).toBeInTheDocument();
  });
});

describe('polling fallback', () => {
  it('polls every two seconds when the stream stays silent', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const user = userEvent.setup({
      advanceTimers: vi.advanceTimersByTime.bind(vi),
    });
    // No EventSource stub: the stream never delivers anything.
    const { state, requests } = installFakeApi(
      signedIn({ connections: [fakeConnection()] }),
    );
    renderApp('/connections');
    const card = await screen.findByRole('region', { name: 'Fake Bank' });
    await user.click(within(card).getByRole('button', { name: 'Sync now' }));
    await waitFor(() =>
      expect(state.connections[0]?.active_job).not.toBeNull(),
    );
    const reads = () =>
      requests.filter((r) => r.method === 'GET' && r.path === '/connections')
        .length;

    // The bank asks while nothing reaches the browser.
    state.connections[0]!.active_job!.status = 'running';
    state.connections[0] = { ...state.connections[0]!, challenge: OTP };
    const before = reads();
    await act(() => vi.advanceTimersByTimeAsync(FALLBACK_AFTER_MS - 100));
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
    await act(() => vi.advanceTimersByTimeAsync(100));
    // React renders the switch to polling, then the first read comes one
    // interval later.
    await act(() => vi.advanceTimersByTimeAsync(POLL_EVERY_MS));
    await act(() => vi.advanceTimersByTimeAsync(POLL_EVERY_MS));
    expect(reads()).toBeGreaterThan(before);
    expect(
      await screen.findByRole('dialog', {
        name: 'Fake Bank asks for a security check',
      }),
    ).toBeInTheDocument();

    // Polling stops once the job no longer runs.
    state.connections[0] = {
      ...state.connections[0]!,
      challenge: null,
      active_job: null,
    };
    await act(() => vi.advanceTimersByTimeAsync(POLL_EVERY_MS * 2));
    const settled = reads();
    await act(() => vi.advanceTimersByTimeAsync(POLL_EVERY_MS * 3));
    expect(reads()).toBe(settled);
  });

  it('does not poll when the stream answers in time', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const user = userEvent.setup({
      advanceTimers: vi.advanceTimersByTime.bind(vi),
    });
    const stream = installFakeEventSource();
    const { state, requests } = installFakeApi(
      signedIn({ connections: [fakeConnection()] }),
    );
    renderApp('/connections');
    const card = await screen.findByRole('region', { name: 'Fake Bank' });
    await waitFor(() => stream.current());
    act(() => stream.current().emit({ type: 'ready' }));
    await user.click(within(card).getByRole('button', { name: 'Sync now' }));
    await waitFor(() =>
      expect(state.connections[0]?.active_job).not.toBeNull(),
    );
    const job = state.connections[0]!.active_job!;
    job.status = 'running';
    act(() =>
      stream.current().emit({
        type: 'job',
        connection_id: CONNECTION.id,
        job_id: job.id,
        status: 'running',
      }),
    );
    await act(() => vi.advanceTimersByTimeAsync(FALLBACK_AFTER_MS));
    const reads = () =>
      requests.filter((r) => r.method === 'GET' && r.path === '/connections')
        .length;
    const settled = reads();
    await act(() => vi.advanceTimersByTimeAsync(POLL_EVERY_MS * 3));
    expect(reads()).toBe(settled);
  });
});
