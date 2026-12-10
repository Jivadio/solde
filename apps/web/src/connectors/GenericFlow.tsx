// SPDX-License-Identifier: AGPL-3.0-or-later
// The fallback for a connector that has no dedicated flow yet: its declared
// fields are all it needs. A connector that grows a specific step gets its
// own flow file next to this one.
import { CredentialFieldsForm } from './CredentialFieldsForm';
import type { ConnectionFlowProps } from './types';

export function GenericFlow(props: ConnectionFlowProps) {
  return <CredentialFieldsForm {...props} />;
}
