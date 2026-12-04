// SPDX-License-Identifier: AGPL-3.0-or-later
// "Connect a bank": the method first (the bank's own connector, or Enable
// Banking), then the bank and the sign-in details its connector asks for.
// The details are sent once, sealed by the server and never shown again.
// Once connected, the first sync starts at once, from this session, so the
// bank's 2FA check can open its dialog.
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { flushSync } from 'react-dom';
import { useState, type FormEvent } from 'react';
import { useTranslation } from 'react-i18next';
import {
  api,
  call,
  type Application,
  type Connector,
  type CredentialField as CredentialFieldDto,
} from '../api/client';
import { errorMessage } from '../api/errors';
import {
  bankApplicationsQuery,
  connectionsQuery,
  connectorsQuery,
} from '../api/queries';
import { Button } from '../components/Button';
import { Dialog, DialogFooter } from '../components/Dialog';
import { Notice } from '../components/Display';
import { SegmentedControl, SelectField, TextField } from '../components/Fields';
import { useToast } from '../components/Toast';
import { ENABLE_BANKING } from '../sync/connections';
import { AspspPicker } from './AspspPicker';
import { ErrorState, LoadingState } from './common';
import { CredentialField } from './credentials';

export type Method = 'direct' | 'enable_banking';

export function AddConnectionDialog({
  open,
  onClose,
  initialMethod = 'direct',
  onConnected,
}: {
  open: boolean;
  onClose: () => void;
  initialMethod?: Method;
  /** The new connection: start its first sync. */
  onConnected: (connectionId: string) => void;
}) {
  const { t } = useTranslation();
  const [busy, setBusy] = useState(false);
  return (
    <Dialog
      open={open}
      onClose={onClose}
      busy={busy}
      title={t('connections.add.title')}
      description={t('connections.add.intro')}
    >
      <AddConnectionBody
        initialMethod={initialMethod}
        onBusy={setBusy}
        onClose={onClose}
        onConnected={onConnected}
      />
    </Dialog>
  );
}

interface FormProps {
  onBusy: (busy: boolean) => void;
  onClose: () => void;
  onConnected: (connectionId: string) => void;
}

function AddConnectionBody({
  initialMethod,
  ...props
}: FormProps & { initialMethod: Method }) {
  const { t } = useTranslation();
  const connectors = useQuery(connectorsQuery);
  const [method, setMethod] = useState<Method>(initialMethod);
  const [directId, setDirectId] = useState('');

  if (connectors.isPending) {
    return (
      <div className="sd-dialog__body">
        <LoadingState />
      </div>
    );
  }
  if (connectors.isError) {
    return (
      <div className="sd-dialog__body">
        <ErrorState
          error={connectors.error}
          onRetry={() => void connectors.refetch()}
        />
      </div>
    );
  }

  const direct = connectors.data.filter((c) => c.id !== ENABLE_BANKING);
  const enableBanking = connectors.data.find((c) => c.id === ENABLE_BANKING);
  const chosen =
    method === 'enable_banking'
      ? enableBanking
      : (direct.find((c) => c.id === directId) ?? direct[0]);

  return (
    <div className="sd-dialog__body sd-form">
      <SegmentedControl<Method>
        label={t('connections.add.method')}
        showLabel
        options={[
          { value: 'direct', label: t('connections.method.direct') },
          {
            value: 'enable_banking',
            label: t('connections.method.enable_banking'),
          },
        ]}
        value={method}
        onChange={setMethod}
      />
      <p className="caption sd-muted">
        {t(`connections.add.methodHint.${method}`)}
      </p>
      {method === 'direct' && direct.length > 0 && (
        <SelectField
          label={t('connections.add.bank')}
          value={chosen?.id ?? ''}
          onChange={(event) => setDirectId(event.target.value)}
          hint={
            chosen?.stability === 'experimental'
              ? t('connections.add.experimental')
              : undefined
          }
        >
          {direct.map((connector) => (
            <option key={connector.id} value={connector.id}>
              {connector.display_name}
            </option>
          ))}
        </SelectField>
      )}
      {chosen ? (
        chosen.id === ENABLE_BANKING ? (
          <EnableBankingForm key={chosen.id} connector={chosen} {...props} />
        ) : (
          <CredentialForm key={chosen.id} connector={chosen} {...props} />
        )
      ) : (
        <>
          <Notice tone="info">
            {method === 'enable_banking'
              ? t('connections.add.noEnableBanking')
              : t('connections.add.noDirect')}
          </Notice>
          <DialogFooter>
            <Button variant="ghost" onClick={props.onClose}>
              {t('common.cancel')}
            </Button>
          </DialogFooter>
        </>
      )}
    </div>
  );
}

function CredentialForm({
  connector,
  onBusy,
  onClose,
  onConnected,
}: FormProps & { connector: Connector }) {
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const toast = useToast();
  const [values, setValues] = useState<Record<string, string>>({});
  const [errors, setErrors] = useState<Record<string, string>>({});
  const [loadingBanks, setLoadingBanks] = useState(false);

  const create = useMutation({
    mutationFn: () =>
      call(
        api.POST('/api/v1/connections', {
          body: {
            connector_id: connector.id,
            credential: JSON.stringify(
              Object.fromEntries(
                connector.credential_fields.map((field) => [
                  field.name,
                  values[field.name] ?? '',
                ]),
              ),
            ),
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
      onConnected(connection.id);
    },
  });

  const submit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const form = event.currentTarget;
    const next: Record<string, string> = {};
    for (const field of connector.credential_fields) {
      if (!(values[field.name] ?? '').trim()) {
        next[field.name] = t('connections.add.fieldRequired');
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

  // An aggregator names the bank it asks consent for. Load its list once the
  // application and its key are known, instead of making the member type the
  // exact ASPSP name from memory.
  const nameField = connector.credential_fields.find(
    (field) => field.name === 'aspsp_name',
  );
  const countryField = connector.credential_fields.find(
    (field) => field.name === 'aspsp_country',
  );
  const aspsp = nameField && countryField ? { nameField, countryField } : null;
  const fields = aspsp
    ? connector.credential_fields.filter(
        (field) => field !== aspsp.nameField && field !== aspsp.countryField,
      )
    : connector.credential_fields;
  const lookupCredential = JSON.stringify(
    Object.fromEntries(
      fields.map((field) => [field.name, values[field.name] ?? '']),
    ),
  );
  const lookupReady = fields.every(
    (field) => (values[field.name] ?? '').trim() !== '',
  );
  // The bank fields are hidden until the list loads (or the member chooses
  // to type them): never let a submit race the lookup with empty fields.
  const aspspReady =
    !aspsp ||
    ((values[aspsp.nameField.name] ?? '').trim() !== '' &&
      (values[aspsp.countryField.name] ?? '').trim() !== '');

  return (
    <form className="sd-form" noValidate onSubmit={submit}>
      {create.isError && (
        <Notice tone="negative" title={t('connections.add.failed')}>
          {errorMessage(t, create.error)}
        </Notice>
      )}
      {fields.map((field) => (
        <CredentialField
          key={field.name}
          field={field}
          value={values[field.name] ?? ''}
          error={errors[field.name]}
          onChange={(value) => change(field.name, value)}
        />
      ))}
      {aspsp && (
        <AspspPicker
          connectorId={connector.id}
          credential={lookupCredential}
          ready={lookupReady}
          nameField={aspsp.nameField}
          countryField={aspsp.countryField}
          name={values[aspsp.nameField.name] ?? ''}
          country={values[aspsp.countryField.name] ?? ''}
          nameError={errors[aspsp.nameField.name]}
          countryError={errors[aspsp.countryField.name]}
          onChange={change}
          onBusy={setLoadingBanks}
        />
      )}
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

/**
 * Enable Banking: one application (its id and signing key) can serve several
 * banks. The member either reuses a stored application and only picks the
 * bank, or creates one here; the server merges both parts and seals them per
 * connection.
 */
function EnableBankingForm(props: FormProps & { connector: Connector }) {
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
    return <CredentialForm {...props} />;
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
}: FormProps & {
  connector: Connector;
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
      onConnected(connection.id);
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
