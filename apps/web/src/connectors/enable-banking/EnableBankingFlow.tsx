// SPDX-License-Identifier: AGPL-3.0-or-later
// Enable Banking's connection flow: one application (its id and signing key)
// can serve several banks. The member either reuses a stored application and
// only picks the bank, or creates one here; the server merges both parts and
// seals them per connection.
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { flushSync } from 'react-dom';
import { useState, type FormEvent } from 'react';
import { useTranslation } from 'react-i18next';
import {
  api,
  call,
  type Application,
  type CredentialField as CredentialFieldDto,
} from '../../api/client';
import { errorMessage } from '../../api/errors';
import { bankApplicationsQuery, connectionsQuery } from '../../api/queries';
import { Button } from '../../components/Button';
import { DialogFooter } from '../../components/Dialog';
import { Notice } from '../../components/Display';
import { SelectField, TextField } from '../../components/Fields';
import { useToast } from '../../components/Toast';
import { AspspPicker } from '../../screens/AspspPicker';
import { LoadingState } from '../../screens/common';
import { CredentialField } from '../../screens/credentials';
import { CredentialFieldsForm } from '../CredentialFieldsForm';
import type { ConnectionFlowProps } from '../types';

export function EnableBankingFlow(props: ConnectionFlowProps) {
  const { connector } = props;
  const applications = useQuery(bankApplicationsQuery);
  const nameField = connector.credential_fields.find(
    (field) => field.name === 'aspsp_name',
  );
  const countryField = connector.credential_fields.find(
    (field) => field.name === 'aspsp_country',
  );
  const applicationFields = connector.credential_fields.filter(
    (field) => field.name !== 'aspsp_name' && field.name !== 'aspsp_country',
  );
  if (applications.isPending) {
    return (
      <div className="sd-dialog__body">
        <LoadingState />
      </div>
    );
  }
  if (!nameField || !countryField || applicationFields.length === 0) {
    // A manifest this flow does not recognise: the declared form still works.
    return <CredentialFieldsForm {...props} />;
  }
  const stored = (applications.data ?? []).filter(
    (application) => application.connector_id === connector.id,
  );
  return (
    <EnableBankingFields
      {...props}
      nameField={nameField}
      countryField={countryField}
      applicationFields={applicationFields}
      stored={stored}
    />
  );
}

function EnableBankingFields({
  connector,
  nameField,
  countryField,
  applicationFields,
  stored,
  onBusy,
  onClose,
  onConnected,
}: ConnectionFlowProps & {
  nameField: CredentialFieldDto;
  countryField: CredentialFieldDto;
  applicationFields: CredentialFieldDto[];
  stored: Application[];
}) {
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const toast = useToast();
  const [selected, setSelected] = useState('');
  const [applicationName, setApplicationName] = useState('');
  const [values, setValues] = useState<Record<string, string>>({});
  const [errors, setErrors] = useState<Record<string, string>>({});
  const [loadingBanks, setLoadingBanks] = useState(false);

  const effectiveId =
    selected === ''
      ? stored[0]?.id
      : selected === 'new'
        ? undefined
        : selected;
  const creating = effectiveId === undefined;

  const aspspCredential = JSON.stringify(
    Object.fromEntries(
      [nameField, countryField].map((field) => [
        field.name,
        values[field.name] ?? '',
      ]),
    ),
  );
  const lookupCredential = JSON.stringify(
    Object.fromEntries(
      applicationFields.map((field) => [
        field.name,
        values[field.name] ?? '',
      ]),
    ),
  );
  const lookupReady =
    !creating ||
    applicationFields.every(
      (field) => (values[field.name] ?? '').trim() !== '',
    );
  const aspspReady =
    (values[nameField.name] ?? '').trim() !== '' &&
    (values[countryField.name] ?? '').trim() !== '';

  const change = (name: string, value: string) =>
    setValues((current) => ({ ...current, [name]: value }));

  const create = useMutation({
    mutationFn: async () => {
      let applicationId = effectiveId;
      let createdApplication: string | undefined;
      if (creating) {
        const application = await call(
          api.POST('/api/v1/bank-applications', {
            body: {
              connector_id: connector.id,
              name: applicationName.trim(),
              credential: lookupCredential,
            },
          }),
        );
        applicationId = application.id;
        createdApplication = application.id;
      }
      try {
        return await call(
          api.POST('/api/v1/connections', {
            body: {
              connector_id: connector.id,
              application: applicationId ?? null,
              credential: aspspCredential,
            },
          }),
        );
      } catch (error) {
        // Never leave an application the member did not get to use.
        if (createdApplication) {
          try {
            await call(
              api.DELETE('/api/v1/bank-applications/{application_id}', {
                params: { path: { application_id: createdApplication } },
              }),
            );
          } catch {
            // The application stays; the member can reuse or delete it.
          }
        }
        throw error;
      }
    },
    onMutate: () => onBusy(true),
    onSettled: () => onBusy(false),
    onSuccess: async (connection) => {
      setValues({});
      setApplicationName('');
      toast(t('connections.add.done', { bank: connector.display_name }));
      onClose();
      await queryClient.invalidateQueries({
        queryKey: bankApplicationsQuery.queryKey,
      });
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
    const required = creating
      ? connector.credential_fields
      : [nameField, countryField];
    const next: Record<string, string> = {};
    for (const field of required) {
      if (!(values[field.name] ?? '').trim()) {
        next[field.name] = t('connections.add.fieldRequired');
      }
    }
    if (creating && !applicationName.trim()) {
      next.application_name = t('connections.add.fieldRequired');
    }
    flushSync(() => setErrors(next));
    if (Object.keys(next).length > 0) {
      form.querySelector<HTMLElement>('[aria-invalid="true"]')?.focus();
      return;
    }
    create.mutate();
  };

  return (
    <form className="sd-form" noValidate onSubmit={submit}>
      {create.isError && (
        <Notice tone="negative" title={t('connections.add.failed')}>
          {errorMessage(t, create.error)}
        </Notice>
      )}
      {stored.length > 0 && (
        <SelectField
          label={t('connections.add.application')}
          hint={t('connections.add.applicationHint')}
          value={selected === '' ? (stored[0]?.id ?? '') : selected}
          onChange={(event) => {
            setSelected(event.target.value);
            setErrors({});
          }}
        >
          {stored.map((application) => (
            <option key={application.id} value={application.id}>
              {application.name}
            </option>
          ))}
          <option value="new">{t('connections.add.newApplication')}</option>
        </SelectField>
      )}
      {creating && (
        <>
          <TextField
            label={t('connections.add.applicationName')}
            value={applicationName}
            error={errors.application_name}
            hint={t('connections.add.applicationNameHint')}
            autoComplete="off"
            onChange={(event) => setApplicationName(event.target.value)}
          />
          {applicationFields.map((field) => (
            <CredentialField
              key={field.name}
              field={field}
              value={values[field.name] ?? ''}
              error={errors[field.name]}
              onChange={(value) => change(field.name, value)}
            />
          ))}
        </>
      )}
      <AspspPicker
        connectorId={connector.id}
        applicationId={creating ? undefined : effectiveId}
        credential={lookupCredential}
        ready={lookupReady}
        nameField={nameField}
        countryField={countryField}
        name={values[nameField.name] ?? ''}
        country={values[countryField.name] ?? ''}
        nameError={errors[nameField.name]}
        countryError={errors[countryField.name]}
        onChange={change}
        onBusy={setLoadingBanks}
      />
      <p className="caption sd-muted">{t('connections.add.sealed')}</p>
      <DialogFooter>
        <Button variant="ghost" onClick={onClose} disabled={create.isPending}>
          {t('common.cancel')}
        </Button>
        <Button
          type="submit"
          icon="link"
          loading={create.isPending}
          disabled={loadingBanks || !aspspReady}
        >
          {t('connections.add.submit')}
        </Button>
      </DialogFooter>
    </form>
  );
}
