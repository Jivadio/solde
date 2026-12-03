// SPDX-License-Identifier: AGPL-3.0-or-later
// Banks screen, 2FA dialog and banners, against the in-memory API and a
// fake event stream (see test/fakeApi.ts and test/fakeEventSource.ts).
import { act, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { Challenge } from './api/client';
import {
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
    expect(within(dialog).getByRole('radio', { name: 'Direct' })).toBeChecked();
    expect(within(dialog).getByLabelText('Bank')).toHaveValue('fake-bank');
    expect(
      within(dialog).getByText(/^Experimental: your bank may change/),
    ).toBeInTheDocument();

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

  it('connects through Enable Banking with the method selector', async () => {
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
      within(dialog).getByRole('radio', { name: 'Enable Banking' }),
    );
    expect(within(dialog).queryByLabelText('Bank')).not.toBeInTheDocument();
    await user.type(
      within(dialog).getByLabelText('Application ID'),
      'fake-application',
    );
    const key = within(dialog).getByLabelText('Private key');
    expect(key.tagName).toBe('TEXTAREA');
    await user.type(key, 'not a real key');
    await user.click(within(dialog).getByRole('button', { name: 'Connect' }));
    await waitFor(() =>
      expect(state.connections[0]?.connector_id).toBe('enable-banking'),
    );
  });

  it('says when the server offers no Enable Banking', async () => {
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
    await user.click(
      within(dialog).getByRole('radio', { name: 'Enable Banking' }),
    );
    expect(
      within(dialog).getByText('This server doesn’t offer Enable Banking.'),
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
    expect(
      within(dialog).getByRole('radio', { name: 'Enable Banking' }),
    ).toBeChecked();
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
