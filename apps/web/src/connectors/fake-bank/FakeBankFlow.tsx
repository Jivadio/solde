// SPDX-License-Identifier: AGPL-3.0-or-later
// Fake Bank's connection flow: the reference connector's own flow. It only
// composes the shared declared form today; keeping it in its own file means
// whatever Fake Bank needs next (a hint, a step) lands here, not in the
// dialog or in another bank's flow.
import { CredentialFieldsForm } from '../CredentialFieldsForm';
import type { ConnectionFlowProps } from '../types';

export function FakeBankFlow(props: ConnectionFlowProps) {
  return <CredentialFieldsForm {...props} />;
}
