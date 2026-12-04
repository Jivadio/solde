// SPDX-License-Identifier: AGPL-3.0-or-later
// Bank applications: one Enable Banking application can serve several banks.
// Its key stays sealed on the server, so this screen only manages metadata,
// rotation and deletion. Rotation is explicit and states its impact; an
// application still used by a connection cannot be deleted.
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { useState, type FormEvent } from 'react';
import { useTranslation } from 'react-i18next';
import {
  api,
  call,
  type Application,
  type CredentialField as CredentialFieldDto,
} from '../api/client';
import { errorMessage } from '../api/errors';
import {
  bankApplicationsQuery,
  connectionsQuery,
  connectorsQuery,
} from '../api/queries';
import { Button } from '../components/Button';
import { Dialog } from '../components/Dialog';
import { Notice } from '../components/Display';
import { useToast } from '../components/Toast';
import { formatDate } from '../lib/dates';
import { useFormatLocale } from '../lib/locale';
import { CredentialField } from './credentials';
import { ErrorState, LoadingState } from './common';

export function ApplicationsDialog({
  open,
  onClose,
}: {
  open: boolean;
  onClose: () => void;
}) {
  const { t } = useTranslation();
  const applications = useQuery(bankApplicationsQuery);
  return (
    <Dialog
      open={open}
      onClose={onClose}
      title={t('connections.applications.title')}
      description={t('connections.applications.intro')}
    >
      <div className="sd-dialog__body sd-stack">
        {applications.isPending ? (
          <LoadingState />
        ) : applications.isError ? (
          <ErrorState
            error={applications.error}
            onRetry={() => void applications.refetch()}
          />
        ) : (applications.data?.length ?? 0) === 0 ? (
          <p className="body sd-muted">
            {t('connections.applications.none')}
          </p>
        ) : (
          applications.data?.map((application) => (
            <ApplicationItem
              key={application.id}
              application={application}
              onClose={onClose}
            />
          ))
        )}
      </div>
    </Dialog>
  );
}

function ApplicationItem({
  application,
  onClose,
}: {
  application: Application;
  onClose: () => void;
}) {
  const { t } = useTranslation();
  const locale = useFormatLocale();
  const queryClient = useQueryClient();
  const toast = useToast();
  const connectors = useQuery(connectorsQuery);
  const connections = useQuery(connectionsQuery);
  const [rotating, setRotating] = useState(false);
  const [confirming, setConfirming] = useState(false);

  const linked = connections.data?.filter(
    (connection) => connection.application_id === application.id,
  ).length;
  const connector = connectors.data?.find(
    (candidate) => candidate.id === application.connector_id,
  );
  const fields = (connector?.credential_fields ?? []).filter(
    (field) => field.name !== 'aspsp_name' && field.name !== 'aspsp_country',
  );

  const remove = useMutation({
    mutationFn: () =>
      call(
        api.DELETE('/api/v1/bank-applications/{application_id}', {
          params: { path: { application_id: application.id } },
        }),
      ),
    onSuccess: async () => {
      toast(t('connections.applications.deleted'));
      setConfirming(false);
      await queryClient.invalidateQueries({
        queryKey: bankApplicationsQuery.queryKey,
      });
      await queryClient.invalidateQueries({
        queryKey: connectionsQuery.queryKey,
      });
    },
  });

  return (
    <section className="sd-stack sd-application" aria-label={application.name}>
      <div className="sd-row">
        <strong className="body">{application.name}</strong>
        {linked !== undefined && (
          <span className="caption sd-muted">
            {t('connections.applications.connections', { count: linked })}
          </span>
        )}
      </div>
      <p className="caption sd-muted">
        {t('connections.applications.created', {
          date: formatDate(application.created_at, locale),
        })}
      </p>
      <div className="sd-row">
        {fields.length > 0 && !rotating && (
          <Button
            size="sm"
            variant="secondary"
            icon="key"
            onClick={() => {
              setConfirming(false);
              setRotating(true);
            }}
          >
            {t('connections.applications.rotate')}
          </Button>
        )}
        {!confirming && (
          <Button
            size="sm"
            variant="danger"
            disabled={linked === undefined || linked > 0}
            onClick={() => {
              remove.reset();
              setRotating(false);
              setConfirming(true);
            }}
          >
            {t('connections.applications.delete')}
          </Button>
        )}
      </div>
      {linked !== undefined && linked > 0 && (
        <p className="caption sd-muted">
          {t('connections.applications.deleteBlocked', { count: linked })}
        </p>
      )}
      {confirming && (
        <Notice
          tone="warning"
          title={t('connections.applications.deleteTitle', {
            name: application.name,
          })}
        >
          <div className="sd-stack">
            <p>{t('connections.applications.deleteBody')}</p>
            {remove.isError && (
              <p className="sd-field__error caption">
                {errorMessage(t, remove.error)}
              </p>
            )}
            <div className="sd-row">
              <Button
                size="sm"
                variant="danger"
                loading={remove.isPending}
                disabled={remove.isPending}
                onClick={() => remove.mutate()}
              >
                {t('connections.applications.deleteConfirm')}
              </Button>
              <Button
                size="sm"
                variant="ghost"
                disabled={remove.isPending}
                onClick={() => setConfirming(false)}
              >
                {t('common.cancel')}
              </Button>
            </div>
          </div>
        </Notice>
      )}
      {rotating && (
        <RotateForm
          application={application}
          fields={fields}
          onClose={() => setRotating(false)}
          onDone={onClose}
        />
      )}
    </section>
  );
}

function RotateForm({
  application,
  fields,
  onClose,
  onDone,
}: {
  application: Application;
  fields: CredentialFieldDto[];
  onClose: () => void;
  onDone: () => void;
}) {
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const toast = useToast();
  const [values, setValues] = useState<Record<string, string>>({});
  const [errors, setErrors] = useState<Record<string, string>>({});

  const rotate = useMutation({
    mutationFn: () =>
      call(
        api.PUT('/api/v1/bank-applications/{application_id}/credential', {
          params: { path: { application_id: application.id } },
          body: {
            credential: JSON.stringify(
              Object.fromEntries(
                fields.map((field) => [field.name, values[field.name] ?? '']),
              ),
            ),
          },
        }),
      ),
    onSuccess: async () => {
      toast(t('connections.applications.rotated'));
      onDone();
      await queryClient.invalidateQueries({
        queryKey: bankApplicationsQuery.queryKey,
      });
      await queryClient.invalidateQueries({
        queryKey: connectionsQuery.queryKey,
      });
    },
  });

  const submit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const form = event.currentTarget;
    const next: Record<string, string> = {};
    for (const field of fields) {
      if (!(values[field.name] ?? '').trim()) {
        next[field.name] = t('connections.add.fieldRequired');
      }
    }
    if (Object.keys(next).length > 0) {
      setErrors(next);
      form.querySelector<HTMLElement>('[aria-invalid="true"]')?.focus();
      return;
    }
    setErrors({});
    rotate.mutate();
  };

  return (
    <form className="sd-form" noValidate onSubmit={submit}>
      <Notice
        tone="info"
        title={t('connections.applications.rotateTitle', {
          name: application.name,
        })}
      >
        <p>{t('connections.applications.rotateHint')}</p>
      </Notice>
      {rotate.isError && (
        <Notice
          tone="negative"
          title={t('connections.applications.rotateFailed')}
        >
          {errorMessage(t, rotate.error)}
        </Notice>
      )}
      {fields.map((field) => (
        <CredentialField
          key={field.name}
          field={field}
          value={values[field.name] ?? ''}
          error={errors[field.name]}
          onChange={(value) =>
            setValues((current) => ({ ...current, [field.name]: value }))
          }
        />
      ))}
      <div className="sd-row">
        <Button type="submit" size="sm" loading={rotate.isPending}>
          {t('connections.applications.rotateSubmit')}
        </Button>
        <Button
          size="sm"
          variant="ghost"
          disabled={rotate.isPending}
          onClick={onClose}
        >
          {t('common.cancel')}
        </Button>
      </div>
    </form>
  );
}
