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
import { api, call, type Connector } from '../api/client';
import { errorMessage } from '../api/errors';
import { connectionsQuery, connectorsQuery } from '../api/queries';
import { Button } from '../components/Button';
import { Dialog, DialogFooter } from '../components/Dialog';
import { Notice } from '../components/Display';
import { SegmentedControl, SelectField } from '../components/Fields';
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
        <CredentialForm key={chosen.id} connector={chosen} {...props} />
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
