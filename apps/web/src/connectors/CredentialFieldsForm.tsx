// SPDX-License-Identifier: AGPL-3.0-or-later
// The declared credential form: one control per field the connector's
// manifest declares, checked against the same `required` and bounds the
// server enforces. No connector name appears here: a flow composes it, or
// brings a component of its own.
import { useMutation, useQueryClient } from '@tanstack/react-query';
import { flushSync } from 'react-dom';
import { useState, type FormEvent } from 'react';
import { useTranslation } from 'react-i18next';
import {
  api,
  call,
  type CredentialField as CredentialFieldDto,
} from '../api/client';
import { errorMessage } from '../api/errors';
import { connectionsQuery } from '../api/queries';
import { Button } from '../components/Button';
import { DialogFooter } from '../components/Dialog';
import { Notice } from '../components/Display';
import { useToast } from '../components/Toast';
import { CredentialField } from '../screens/credentials';
import type { ConnectionFlowProps } from './types';

/**
 * Whether `value` fits what the field declares: digits only for a `digits`
 * field, then its length bounds. Mirrors the server's check, so a value it
 * would refuse is caught before the request.
 */
export function acceptsCredential(
  field: CredentialFieldDto,
  value: string,
): boolean {
  const length = [...value].length;
  const { exact_length, min_length, max_length } = field.constraints;
  if (field.kind === 'digits' && !/^\d+$/.test(value)) return false;
  if (exact_length != null && length !== exact_length) return false;
  if (min_length != null && length < min_length) return false;
  if (max_length != null && length > max_length) return false;
  return true;
}

/** The credential object to send: declared fields the member filled, nothing else. */
export function credentialPayload(
  connector: ConnectionFlowProps['connector'],
  values: Record<string, string>,
): string {
  return JSON.stringify(
    Object.fromEntries(
      connector.credential_fields
        .map((field) => [field.name, values[field.name] ?? ''] as const)
        .filter(([, value]) => value.trim() !== ''),
    ),
  );
}

/** The form of a connector whose sign-in is its declared fields alone. */
export function CredentialFieldsForm({
  connector,
  onBusy,
  onClose,
  onConnected,
}: ConnectionFlowProps) {
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const toast = useToast();
  const [values, setValues] = useState<Record<string, string>>({});
  const [errors, setErrors] = useState<Record<string, string>>({});

  const create = useMutation({
    mutationFn: () =>
      call(
        api.POST('/api/v1/connections', {
          body: {
            connector_id: connector.id,
            credential: credentialPayload(connector, values),
          },
        }),
      ),
    onMutate: () => onBusy(true),
    onSettled: () => onBusy(false),
    onSuccess: async (connection) => {
      // The details now live sealed on the server only.
      setValues({});
      toast(t('connections.add.done', { bank: connector.display_name }));
      onClose();
      await queryClient.invalidateQueries({
        queryKey: connectionsQuery.queryKey,
      });
      void onConnected(connection.id).catch(() => {
        // The Banks screen shows the failed first sync on the new card.
      });
    },
  });
  const submit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const form = event.currentTarget;
    const next: Record<string, string> = {};
    for (const field of connector.credential_fields) {
      const value = values[field.name] ?? '';
      if (!value.trim()) {
        // A blank optional field is left out of the credential.
        if (field.required) next[field.name] = t('connections.add.fieldRequired');
        continue;
      }
      if (!acceptsCredential(field, value)) {
        next[field.name] = t('connections.add.fieldInvalid');
      }
    }
    flushSync(() => setErrors(next));
    if (Object.keys(next).length > 0) {
      form.querySelector<HTMLElement>('[aria-invalid="true"]')?.focus();
      return;
    }
    create.mutate();
  };

  const change = (name: string, value: string) =>
    setValues((current) => ({ ...current, [name]: value }));

  return (
    <form className="sd-form" noValidate onSubmit={submit}>
      {create.isError && (
        <Notice tone="negative" title={t('connections.add.failed')}>
          {errorMessage(t, create.error)}
        </Notice>
      )}
      {connector.credential_fields.map((field) => (
        <CredentialField
          key={field.name}
          field={field}
          value={values[field.name] ?? ''}
          error={errors[field.name]}
          onChange={(value) => change(field.name, value)}
        />
      ))}
      <p className="caption sd-muted">{t('connections.add.sealed')}</p>
      <DialogFooter>
        <Button variant="ghost" onClick={onClose} disabled={create.isPending}>
          {t('common.cancel')}
        </Button>
        <Button type="submit" icon="link" loading={create.isPending}>
          {t('connections.add.submit')}
        </Button>
      </DialogFooter>
    </form>
  );
}
