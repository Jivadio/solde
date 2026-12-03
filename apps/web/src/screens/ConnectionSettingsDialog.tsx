// SPDX-License-Identifier: AGPL-3.0-or-later
// A bank's settings: where its transactions come from (the bank's own
// connector or Enable Banking; only the owner switches, never Solde by
// itself) and how often it syncs on its own.
import { useMutation, useQueryClient } from '@tanstack/react-query';
import { useState } from 'react';
import { useTranslation } from 'react-i18next';
import { api, call, type Connection, type Source } from '../api/client';
import { errorMessage } from '../api/errors';
import { connectionsQuery } from '../api/queries';
import { Button } from '../components/Button';
import { Dialog, DialogFooter } from '../components/Dialog';
import { Notice } from '../components/Display';
import { SegmentedControl, SelectField } from '../components/Fields';
import { useToast } from '../components/Toast';
import { ENABLE_BANKING } from '../sync/connections';

const HOUR = 3600;
/** The intervals offered, in seconds: one hour to one week. */
export const INTERVALS = [HOUR, 6 * HOUR, 12 * HOUR, 24 * HOUR, 168 * HOUR];
/** What a connection without a schedule gets when turned on. */
const DEFAULT_INTERVAL = 6 * HOUR;

/** "Every 6 hours", "Every day", "Every 7 days". */
export function intervalLabel(
  t: ReturnType<typeof useTranslation>['t'],
  seconds: number,
): string {
  const hours = Math.round(seconds / HOUR);
  return hours % 24 === 0
    ? t('connections.schedule.everyDays', { count: hours / 24 })
    : t('connections.schedule.everyHours', { count: hours });
}

export function ConnectionSettingsDialog({
  connection,
  bank,
  onClose,
}: {
  connection: Connection | null;
  bank: string;
  onClose: () => void;
}) {
  const { t } = useTranslation();
  const [busy, setBusy] = useState(false);
  return (
    <Dialog
      open={connection !== null}
      onClose={onClose}
      busy={busy}
      title={t('connections.settings.title', { bank })}
    >
      {connection && (
        <SettingsForm
          connection={connection}
          bank={bank}
          onBusy={setBusy}
          onClose={onClose}
        />
      )}
    </Dialog>
  );
}

function SettingsForm({
  connection,
  bank,
  onBusy,
  onClose,
}: {
  connection: Connection;
  bank: string;
  onBusy: (busy: boolean) => void;
  onClose: () => void;
}) {
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const toast = useToast();
  const direct = connection.connector_id !== ENABLE_BANKING;
  const initialSchedule =
    connection.schedule?.enabled === true
      ? String(connection.schedule.interval_seconds)
      : 'off';
  const [source, setSource] = useState<Source>(connection.source);
  const [schedule, setSchedule] = useState(initialSchedule);
  const intervals = INTERVALS.includes(
    connection.schedule?.interval_seconds ?? DEFAULT_INTERVAL,
  )
    ? INTERVALS
    : [
        ...INTERVALS,
        connection.schedule?.interval_seconds ?? DEFAULT_INTERVAL,
      ].sort((a, b) => a - b);

  const save = useMutation({
    mutationFn: async () => {
      const path = { connection_id: connection.id };
      if (schedule !== initialSchedule) {
        await call(
          api.PUT('/api/v1/connections/{connection_id}/schedule', {
            params: { path },
            body:
              schedule === 'off'
                ? {
                    interval_seconds:
                      connection.schedule?.interval_seconds ?? DEFAULT_INTERVAL,
                    enabled: false,
                  }
                : { interval_seconds: Number(schedule), enabled: true },
          }),
        );
      }
      if (direct && source !== connection.source) {
        await call(
          api.PUT('/api/v1/connections/{connection_id}/source', {
            params: { path },
            body: { source },
          }),
        );
      }
    },
    onMutate: () => onBusy(true),
    onSettled: async () => {
      onBusy(false);
      await queryClient.invalidateQueries({
        queryKey: connectionsQuery.queryKey,
      });
    },
    onSuccess: () => {
      toast(t('connections.settings.saved'));
      onClose();
    },
  });

  return (
    <form
      className="sd-dialog__body sd-form"
      noValidate
      onSubmit={(event) => {
        event.preventDefault();
        save.mutate();
      }}
    >
      {save.isError && (
        <Notice tone="negative" title={t('connections.settings.failed')}>
          {errorMessage(t, save.error)}
        </Notice>
      )}
      {direct && (
        <>
          <SegmentedControl<Source>
            label={t('connections.settings.source')}
            showLabel
            options={[
              { value: 'direct', label: t('connections.method.direct') },
              {
                value: 'enable_banking',
                label: t('connections.method.enable_banking'),
              },
            ]}
            value={source}
            onChange={setSource}
          />
          <p className="caption sd-muted">
            {t('connections.settings.sourceHint', { bank })}
          </p>
        </>
      )}
      <SelectField
        label={t('connections.settings.schedule')}
        hint={t('connections.settings.scheduleHint')}
        value={schedule}
        onChange={(event) => setSchedule(event.target.value)}
      >
        <option value="off">{t('connections.schedule.off')}</option>
        {intervals.map((seconds) => (
          <option key={seconds} value={String(seconds)}>
            {intervalLabel(t, seconds)}
          </option>
        ))}
      </SelectField>
      <DialogFooter>
        <Button variant="ghost" onClick={onClose} disabled={save.isPending}>
          {t('common.cancel')}
        </Button>
        <Button type="submit" loading={save.isPending}>
          {t('connections.settings.save')}
        </Button>
      </DialogFooter>
    </form>
  );
}
