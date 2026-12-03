// SPDX-License-Identifier: AGPL-3.0-or-later
// Labels of connector credential fields: known names are translated, the
// others keep the connector's English label.
import { useTranslation } from 'react-i18next';
import type { CredentialField } from '../api/client';

const KNOWN_FIELDS = ['username', 'password', 'pin', 'phone_number'] as const;
type KnownField = (typeof KNOWN_FIELDS)[number];

function isKnown(name: string): name is KnownField {
  return (KNOWN_FIELDS as readonly string[]).includes(name);
}

export function CredentialLabel({ field }: { field: CredentialField }) {
  const { t } = useTranslation();
  return (
    <>{isKnown(field.name) ? t(`credentials.${field.name}`) : field.label}</>
  );
}
