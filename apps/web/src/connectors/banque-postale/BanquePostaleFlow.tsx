// SPDX-License-Identifier: AGPL-3.0-or-later
// La Banque Postale asks the six-digit code at login, on the bank's own
// shuffled keypad, and only while a sync runs. The connection itself needs the
// customer identifier alone; this flow says so before the shared form.
import { useTranslation } from 'react-i18next';
import { Notice } from '../../components/Display';
import { CredentialFieldsForm } from '../CredentialFieldsForm';
import type { ConnectionFlowProps } from '../types';

export function BanquePostaleFlow(props: ConnectionFlowProps) {
  const { t } = useTranslation();
  return (
    <>
      <Notice tone="info">{t('connections.add.lbpKeypad')}</Notice>
      <CredentialFieldsForm {...props} />
    </>
  );
}
