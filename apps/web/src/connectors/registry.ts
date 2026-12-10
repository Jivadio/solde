// SPDX-License-Identifier: AGPL-3.0-or-later
// The one place a setup flow name meets its component. Each connector
// declares the flow it needs in its manifest (`setup_flow`); this map holds
// the flows the web app ships, compiled in: a connector never sends
// JavaScript and nothing is loaded from the server.
//
// A flow the app does not know fails explicitly (the dialog says so) instead
// of guessing a form that would not match what its connector expects. A new
// connector that needs no step of its own declares `generic`.
import type { ComponentType } from 'react';
import { BanquePostaleFlow } from './banque-postale/BanquePostaleFlow';
import { EnableBankingFlow } from './enable-banking/EnableBankingFlow';
import { FakeBankFlow } from './fake-bank/FakeBankFlow';
import { GenericFlow } from './GenericFlow';
import { TradeRepublicFlow } from './trade-republic/TradeRepublicFlow';
import type { ConnectionFlowProps } from './types';

const FLOWS: Readonly<Record<string, ComponentType<ConnectionFlowProps>>> = {
  // The reference flow: a connector's own file, even when it composes only
  // the shared fields. Copy it when adding a connector.
  'fake-bank': FakeBankFlow,
  // Its application + bank-choice flow.
  'enable-banking': EnableBankingFlow,
  // Normalises the mobile number and keeps the security check in the dialog.
  'trade-republic': TradeRepublicFlow,
  // Identifier only; the six-digit code is asked on the bank's keypad during
  // the first sync, then the mobile approval follows.
  'banque-postale': BanquePostaleFlow,
  // No step of its own yet: the declared fields alone.
  generic: GenericFlow,
};

/** The component of `setupFlow`, if this build of the app ships it. */
export function connectionFlow(
  setupFlow: string,
): ComponentType<ConnectionFlowProps> | undefined {
  // Own properties only: a connector naming `constructor` or `toString` must
  // not resolve to an `Object.prototype` member. An unknown flow is a plain
  // "no flow", never a guessed component.
  return Object.hasOwn(FLOWS, setupFlow) ? FLOWS[setupFlow] : undefined;
}
