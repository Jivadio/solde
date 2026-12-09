// SPDX-License-Identifier: AGPL-3.0-or-later
// The connector flow registry and the declared credential form: one flow per
// connector, and the `required` / bounds checks the server also applies.
import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import type { Connector } from './api/client';
import {
  acceptsCredential,
  credentialPayload,
} from './connectors/CredentialFieldsForm';
import { FakeBankFlow } from './connectors/fake-bank/FakeBankFlow';
import { GenericFlow } from './connectors/GenericFlow';
import { connectionFlow } from './connectors/registry';
import { FAKE_BANK, householdState, installFakeApi, JANE } from './test/fakeApi';
import { renderApp } from './test/render';

describe('connector flows', () => {
  it('resolves a declared flow and refuses an unknown one', () => {
    expect(connectionFlow('fake-bank')).toBe(FakeBankFlow);
    expect(connectionFlow('generic')).toBe(GenericFlow);
    // No flow, no guessed form: the dialog says so instead.
    expect(connectionFlow('some-new-bank')).toBeUndefined();
    // A name that shadows an `Object.prototype` member is unknown too.
    expect(connectionFlow('constructor')).toBeUndefined();
    expect(connectionFlow('toString')).toBeUndefined();
    expect(connectionFlow('hasOwnProperty')).toBeUndefined();
  });

  it('checks digits and bounds as the server does', () => {
    const digits = FAKE_BANK.credential_fields[0];
    expect(acceptsCredential({ ...digits!, kind: 'digits', constraints: { exact_length: 6 } }, '123456')).toBe(true);
    expect(acceptsCredential({ ...digits!, kind: 'digits', constraints: { exact_length: 6 } }, '12345')).toBe(false);
    expect(acceptsCredential({ ...digits!, kind: 'digits', constraints: { exact_length: 6 } }, '12345a')).toBe(false);
    const bounded = { ...digits!, constraints: { min_length: 2, max_length: 4 } };
    expect(acceptsCredential(bounded, 'a')).toBe(false);
    expect(acceptsCredential(bounded, 'abcd')).toBe(true);
    expect(acceptsCredential(bounded, 'abcde')).toBe(false);
  });

  it('leaves a blank optional field out of the credential', () => {
    const connector: Connector = {
      ...FAKE_BANK,
      credential_fields: [
        { ...FAKE_BANK.credential_fields[0]!, required: true },
        {
          name: 'label',
          label: 'Label',
          kind: 'text',
          required: false,
          constraints: {},
        },
      ],
    };
    expect(credentialPayload(connector, { username: 'jane.doe', label: '' })).toBe(
      JSON.stringify({ username: 'jane.doe' }),
    );
  });

  it('renders a digits field and refuses a code of the wrong length', async () => {
    const user = userEvent.setup();
    const codeBank: Connector = {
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
          name: 'code',
          label: 'Six-digit code',
          kind: 'digits',
          required: true,
          constraints: { exact_length: 6 },
        },
        {
          name: 'label',
          label: 'Label',
          kind: 'text',
          required: false,
          constraints: {},
        },
      ],
    };
    const { state } = installFakeApi(
      householdState({
        session: JANE.user.id,
        connectors: [codeBank],
      }),
    );
    renderApp('/connections');
    await user.click(
      await screen.findByRole('button', { name: 'Connect a bank' }),
    );
    const dialog = await screen.findByRole('dialog', {
      name: 'Connect a bank',
    });
    // The badge is announced as the row's description, not its name.
    expect(
      within(dialog).getByRole('button', { name: 'Fake Bank' }),
    ).toHaveAccessibleDescription('Experimental');
    await user.click(
      within(dialog).getByRole('button', { name: 'Fake Bank' }),
    );
    // The flow repeats what "Experimental" means, for everyone.
    expect(
      within(dialog).getByText(/^Experimental: your bank may change/),
    ).toBeInTheDocument();

    const code = within(dialog).getByLabelText('Six-digit code');
    expect(code).toHaveAttribute('type', 'password');
    expect(code).toHaveAttribute('inputmode', 'numeric');
    expect(code).toHaveAttribute('maxlength', '6');
    expect(within(dialog).getByText('(optional)')).toBeInTheDocument();

    // Only the two required fields complain when the form is empty.
    await user.click(within(dialog).getByRole('button', { name: 'Connect' }));
    expect(within(dialog).getAllByText('Fill in this field.')).toHaveLength(2);

    await user.type(within(dialog).getByLabelText('Username'), 'demo-user');
    await user.type(code, '12345');
    await user.click(within(dialog).getByRole('button', { name: 'Connect' }));
    expect(
      within(dialog).getByText('Check this value.'),
    ).toBeInTheDocument();
    expect(state.connections).toHaveLength(0);

    await user.type(code, '6');
    await user.click(within(dialog).getByRole('button', { name: 'Connect' }));
    await waitFor(() => expect(state.connections).toHaveLength(1));
    expect(JSON.parse(state.credentials[0] ?? '')).toEqual({
      username: 'demo-user',
      code: '123456',
    });
  });

  it('locks the flow while the connection is being saved', async () => {
    const user = userEvent.setup();
    const { fetchMock } = installFakeApi(
      householdState({ session: JANE.user.id }),
    );
    const answer = fetchMock.getMockImplementation();
    // Hold the create request open, so the dialog stays busy.
    fetchMock.mockImplementation(async (input: RequestInfo | URL) => {
      const request = input instanceof Request ? input : new Request(input);
      if (
        request.method === 'POST' &&
        request.url.endsWith('/api/v1/connections')
      ) {
        await new Promise((resolve) => setTimeout(resolve, 100));
      }
      return answer!(input);
    });
    renderApp('/connections');
    await user.click(
      await screen.findByRole('button', { name: 'Connect a bank' }),
    );
    const dialog = await screen.findByRole('dialog', {
      name: 'Connect a bank',
    });
    await user.click(within(dialog).getByRole('button', { name: 'Fake Bank' }));
    await user.type(within(dialog).getByLabelText('Username'), 'demo-user');
    await user.type(within(dialog).getByLabelText('Password'), 'demo-pass');
    await user.click(within(dialog).getByRole('button', { name: 'Connect' }));
    // The bank list cannot come back mid-request: the flow would unmount and
    // its response would never be handled.
    await waitFor(() =>
      expect(
        within(dialog).getByRole('button', { name: 'Choose another bank' }),
      ).toBeDisabled(),
    );
    // ...and the request still lands.
    await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument());
  });

  it('says so when a connector has no flow', async () => {
    const user = userEvent.setup();
    const unknown: Connector = {
      id: 'some-new-bank',
      display_name: 'Some New Bank',
      setup_flow: 'some-new-flow',
      stability: 'experimental',
      credential_fields: [
        {
          name: 'username',
          label: 'Username',
          kind: 'text',
          required: true,
          constraints: {},
        },
      ],
    };
    installFakeApi(
      householdState({
        session: JANE.user.id,
        connectors: [unknown],
      }),
    );
    renderApp('/connections');
    await user.click(
      await screen.findByRole('button', { name: 'Connect a bank' }),
    );
    const dialog = await screen.findByRole('dialog', {
      name: 'Connect a bank',
    });
    await user.click(
      within(dialog).getByRole('button', { name: 'Some New Bank' }),
    );
    expect(
      await within(dialog).findByText(
        'This version of Solde has no setup form for this bank. Update Solde to connect it.',
      ),
    ).toBeInTheDocument();
  });
});
