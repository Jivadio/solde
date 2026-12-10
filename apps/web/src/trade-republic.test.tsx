// SPDX-License-Identifier: AGPL-3.0-or-later
// Trade Republic's own connection flow: the mobile number is normalised for
// the bank, and its security check is answered inside the connection dialog
// instead of the shared 2FA dialog.
import { act, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import type { Challenge, Connection } from './api/client';
import { connectionFlow } from './connectors/registry';
import {
  TradeRepublicFlow,
  normalizePhone,
  validPhone,
  withoutChallenge,
} from './connectors/trade-republic/TradeRepublicFlow';
import {
  JANE,
  FAKE_BANK,
  TRADE_REPUBLIC,
  fakeConnection,
  householdState,
  installFakeApi,
} from './test/fakeApi';
import { installFakeEventSource } from './test/fakeEventSource';
import { renderApp } from './test/render';

const OTP: Challenge = {
  id: '00000000-0000-7000-8000-0000000000e1',
  connection_id: '',
  kind: 'one_time_code',
  url: null,
};

function setup() {
  const stream = installFakeEventSource();
  const fake = installFakeApi(
    householdState({ session: JANE.user.id, connectors: [TRADE_REPUBLIC] }),
  );
  renderApp('/connections');
  return { ...fake, stream };
}

async function openFlow(user: ReturnType<typeof userEvent.setup>) {
  await user.click(
    await screen.findByRole('button', { name: 'Connect a bank' }),
  );
  const dialog = await screen.findByRole('dialog', {
    name: 'Connect a bank',
  });
  await user.click(
    within(dialog).getByRole('button', { name: 'Trade Republic' }),
  );
  return dialog;
}

async function createConnection(
  user: ReturnType<typeof userEvent.setup>,
  dialog: HTMLElement,
) {
  await user.type(
    within(dialog).getByLabelText('Mobile number'),
    '07 12 34 56 78',
  );
  await user.type(within(dialog).getByLabelText('PIN'), '1234');
  await user.click(within(dialog).getByRole('button', { name: 'Connect' }));
}

function connectAndChallenge(
  state: ReturnType<typeof setup>['state'],
  stream: ReturnType<typeof setup>['stream'],
  connection: Connection,
  challenge: Challenge,
) {
  state.connections[0] = { ...connection, challenge };
  act(() => {
    stream.current().emit({ type: 'ready' });
    stream.current().emit({
      type: 'challenge_raised',
      connection_id: connection.id,
      challenge,
    });
  });
}

describe('Trade Republic flow', () => {
  it('resolves its own flow and normalises mobile numbers', () => {
    expect(connectionFlow('trade-republic')).toBe(TradeRepublicFlow);
    expect(normalizePhone('07 12 34 56 78', '33', true)).toBe('+33712345678');
    expect(normalizePhone('+33 7 12 34 56 78', '33', true)).toBe(
      '+33712345678',
    );
    expect(normalizePhone('0033 7 12 34 56 78', '33', true)).toBe(
      '+33712345678',
    );
    expect(normalizePhone('33712345678', '33', true)).toBe('+33712345678');
    // Italy has no trunk 0: its 39x mobiles keep those digits.
    expect(normalizePhone('3931234567', '39', false)).toBe('+393931234567');
    expect(normalizePhone('333 123 4567', '39', false)).toBe('+393331234567');
    expect(normalizePhone('612345678', '34', false)).toBe('+34612345678');
    expect(validPhone('+33712345678')).toBe(true);
    expect(validPhone('+337')).toBe(false);
    expect(validPhone('0712345678')).toBe(false);
  });

  it('drops only the answered check from the cached connections', () => {
    const list = [fakeConnection({ challenge: OTP })];
    expect(withoutChallenge(list, OTP.id)?.[0]?.challenge).toBeNull();
    expect(withoutChallenge(list, 'another-check')?.[0]?.challenge).toEqual(
      OTP,
    );
    expect(withoutChallenge(null, OTP.id)).toBeNull();
  });

  it('turns a national number into E.164 and keeps the dialog open', async () => {
    const user = userEvent.setup();
    const { state } = setup();
    const dialog = await openFlow(user);
    await createConnection(user, dialog);

    await waitFor(() => expect(state.connections).toHaveLength(1));
    expect(JSON.parse(state.credentials[0] ?? '')).toEqual({
      phone: '+33712345678',
      pin: '1234',
    });
    expect(
      screen.getByRole('dialog', { name: 'Connect a bank' }),
    ).toBeInTheDocument();
    expect(
      within(dialog).getByText('Signing in to Trade Republic…'),
    ).toBeInTheDocument();
  });

  it('refuses an unusable number before calling the API', async () => {
    const user = userEvent.setup();
    const { state } = setup();
    const dialog = await openFlow(user);

    await user.type(within(dialog).getByLabelText('Mobile number'), '07');
    await user.type(within(dialog).getByLabelText('PIN'), '1234');
    await user.click(within(dialog).getByRole('button', { name: 'Connect' }));
    expect(
      within(dialog).getByText('Enter a valid mobile number.'),
    ).toBeInTheDocument();
    expect(state.connections).toHaveLength(0);
    expect(state.credentials).toHaveLength(0);
  });

  it('answers a one-time code inside the connection dialog', async () => {
    const user = userEvent.setup();
    const { state, stream } = setup();
    const dialog = await openFlow(user);
    await createConnection(user, dialog);
    await waitFor(() => expect(state.connections).toHaveLength(1));
    const connection = state.connections[0]!;

    const challenge = { ...OTP, connection_id: connection.id };
    connectAndChallenge(state, stream, connection, challenge);

    const code = await within(dialog).findByLabelText('Code');
    // The shared 2FA dialog never opens on top of this one.
    expect(
      screen.queryByRole('dialog', {
        name: 'Trade Republic asks for a security check',
      }),
    ).not.toBeInTheDocument();
    await user.type(code, '123456');
    await user.click(within(dialog).getByRole('button', { name: 'Send' }));
    await waitFor(() => expect(state.answers).toEqual(['123456']));
    // The form is gone before the refetch: the same code cannot be sent twice.
    await waitFor(() =>
      expect(within(dialog).queryByLabelText('Code')).not.toBeInTheDocument(),
    );
  });

  it('shows the connected result and clears the PIN from the dialog', async () => {
    const user = userEvent.setup();
    const { state, stream } = setup();
    const dialog = await openFlow(user);
    await createConnection(user, dialog);
    await waitFor(() => expect(state.connections).toHaveLength(1));
    const connection = state.connections[0]!;
    expect(screen.queryByDisplayValue('1234')).not.toBeInTheDocument();

    const job = {
      ...connection.active_job!,
      status: 'succeeded' as const,
      finished_at: '2026-11-10T11:00:05.000000Z',
    };
    state.connections[0] = { ...connection, active_job: null, latest_job: job };
    act(() => {
      stream.current().emit({
        type: 'job',
        connection_id: connection.id,
        job_id: job.id,
        status: 'succeeded',
      });
    });

    expect(
      await within(dialog).findByText('Trade Republic connected'),
    ).toBeInTheDocument();
    await user.click(within(dialog).getByRole('button', { name: 'Done' }));
    await waitFor(() =>
      expect(screen.queryByRole('dialog')).not.toBeInTheDocument(),
    );
  });

  it('shows a failed start and lets the member retry it', async () => {
    const user = userEvent.setup();
    const { state } = setup();
    state.failSync = true;
    const dialog = await openFlow(user);
    await createConnection(user, dialog);
    await waitFor(() => expect(state.connections).toHaveLength(1));

    expect(
      await within(dialog).findByText('The sign-in couldn’t start'),
    ).toBeInTheDocument();
    state.failSync = false;
    await user.click(
      within(dialog).getByRole('button', { name: 'Try the sync again' }),
    );
    await waitFor(() =>
      expect(state.connections[0]?.active_job).not.toBeNull(),
    );
    expect(
      within(dialog).getByText('Signing in to Trade Republic…'),
    ).toBeInTheDocument();
  });

  it('asks the member to approve in the app when the bank uses that factor', async () => {
    const user = userEvent.setup();
    const { state, stream } = setup();
    const dialog = await openFlow(user);
    await createConnection(user, dialog);
    await waitFor(() => expect(state.connections).toHaveLength(1));
    const connection = state.connections[0]!;

    connectAndChallenge(state, stream, connection, {
      ...OTP,
      connection_id: connection.id,
      kind: 'app_approval',
    });

    expect(
      await within(dialog).findByText(/Open the Trade Republic app/),
    ).toBeInTheDocument();
    await user.click(
      within(dialog).getByRole('button', { name: 'I approved it' }),
    );
    await waitFor(() => expect(state.answers).toEqual(['']));
  });

  it('defers the check to the card when it is closed unanswered', async () => {
    const user = userEvent.setup();
    const { state, stream } = setup();
    const dialog = await openFlow(user);
    await createConnection(user, dialog);
    await waitFor(() => expect(state.connections).toHaveLength(1));
    const connection = state.connections[0]!;
    connectAndChallenge(state, stream, connection, {
      ...OTP,
      connection_id: connection.id,
    });

    await within(dialog).findByLabelText('Code');
    await user.click(within(dialog).getByRole('button', { name: 'Later' }));
    // Deferred: the shared dialog must not pop up for the check we put aside.
    expect(
      await screen.findByRole('region', { name: 'Trade Republic' }),
    ).toBeInTheDocument();
    expect(
      screen.queryByRole('dialog', {
        name: 'Trade Republic asks for a security check',
      }),
    ).not.toBeInTheDocument();
    // The card's banner brings the check back.
    await user.click(
      screen.getByRole('button', { name: 'Answer the check' }),
    );
    expect(
      await screen.findByRole('dialog', {
        name: 'Trade Republic asks for a security check',
      }),
    ).toBeInTheDocument();
  });

  it('shows an expired check as action required, without a code field', async () => {
    const user = userEvent.setup();
    const { state, stream } = setup();
    const dialog = await openFlow(user);
    await createConnection(user, dialog);
    await waitFor(() => expect(state.connections).toHaveLength(1));
    const connection = state.connections[0]!;
    const jobId = connection.active_job?.id ?? '';
    state.connections[0] = {
      ...connection,
      challenge: null,
      needs_user_action: true,
    };
    act(() => {
      stream.current().emit({
        type: 'needs_user_action',
        connection_id: connection.id,
        job_id: jobId,
        reason: 'challenge_expired',
      });
    });

    expect(
      await within(dialog).findByText('Trade Republic needs you'),
    ).toBeInTheDocument();
    expect(within(dialog).queryByLabelText('Code')).not.toBeInTheDocument();
  });

  it('keeps the form and sends nothing when the bank is refused', async () => {
    const user = userEvent.setup();
    const { state, requests } = setup();
    state.failConnections = true;
    const dialog = await openFlow(user);
    await createConnection(user, dialog);

    expect(
      await within(dialog).findByText('The bank wasn’t connected'),
    ).toBeInTheDocument();
    expect(state.connections).toHaveLength(0);
    expect(requests.some((request) => request.path.endsWith('/sync'))).toBe(
      false,
    );
  });

  it('keeps the code form when the bank rejects the answer', async () => {
    const user = userEvent.setup();
    const { state, stream } = setup();
    const dialog = await openFlow(user);
    await createConnection(user, dialog);
    await waitFor(() => expect(state.connections).toHaveLength(1));
    const connection = state.connections[0]!;
    connectAndChallenge(state, stream, connection, {
      ...OTP,
      connection_id: connection.id,
    });
    state.rejectAnswer = true;

    await user.type(await within(dialog).findByLabelText('Code'), '000000');
    await user.click(within(dialog).getByRole('button', { name: 'Send' }));
    expect(
      await within(dialog).findByText('Your answer wasn’t sent'),
    ).toBeInTheDocument();
    expect(within(dialog).getByLabelText('Code')).toBeInTheDocument();
    expect(state.answers).toEqual([]);
  });

  it('leaves another connection’s check to the shared dialog', async () => {
    const user = userEvent.setup();
    const stream = installFakeEventSource();
    const other = fakeConnection({
      id: '00000000-0000-7000-8000-0000000000c9',
      connector_id: 'fake-bank',
    });
    const { state } = installFakeApi(
      householdState({
        session: JANE.user.id,
        connectors: [TRADE_REPUBLIC, FAKE_BANK],
        connections: [other],
      }),
    );
    renderApp('/connections');
    const dialog = await openFlow(user);
    await createConnection(user, dialog);
    await waitFor(() =>
      expect(
        state.connections.some((c) => c.connector_id === 'trade-republic'),
      ).toBe(true),
    );

    // The other bank asks for its own check while the Trade Republic dialog
    // is open: its shared dialog must still appear.
    const challenge = {
      ...OTP,
      connection_id: other.id,
      id: '00000000-0000-7000-8000-0000000000e9',
    };
    state.connections[0] = { ...other, challenge };
    act(() => {
      stream.current().emit({
        type: 'challenge_raised',
        connection_id: other.id,
        challenge,
      });
    });
    expect(
      await screen.findByRole('dialog', {
        name: 'Fake Bank asks for a security check',
      }),
    ).toBeInTheDocument();
    // The Trade Republic step holds no code field for that other bank.
    expect(within(dialog).queryByLabelText('Code')).not.toBeInTheDocument();
  });
});
