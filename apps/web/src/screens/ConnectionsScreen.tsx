// SPDX-License-Identifier: AGPL-3.0-or-later
// Banks: the member's own bank connections (nobody else sees them). Each
// card says where the bank stands, syncs it by hand from this session
// (so the bank may ask for 2FA), and carries its banners: "action
// required" when a sync waits for the member, a waiting 2FA check whose
// dialog was put aside, and the "switch to Enable Banking" proposal when
// the bank's own connector broke. Solde never switches the source itself.
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { Link } from '@tanstack/react-router';
import { useState } from 'react';
import { useTranslation } from 'react-i18next';
import { api, call, type Connection } from '../api/client';
import { errorMessage } from '../api/errors';
import { connectionsQuery, bankApplicationsQuery } from '../api/queries';
import { Button } from '../components/Button';
import { ConfirmDialog } from '../components/Dialog';
import { Badge, Card, Notice } from '../components/Display';
import { Menu } from '../components/Menu';
import { EmptyState } from '../components/States';
import { useToast } from '../components/Toast';
import { formatDate, formatDateTime } from '../lib/dates';
import { useFormatLocale } from '../lib/locale';
import {
  ENABLE_BANKING,
  useConnectorName,
  useConsentNotice,
  useSyncNow,
} from '../sync/connections';
import { isRunning, useSyncEvents } from '../sync/SyncEvents';
import { AddConnectionDialog } from './AddConnectionDialog';
import { ApplicationsDialog } from './ApplicationsDialog';
import {
  ConnectionSettingsDialog,
  intervalLabel,
} from './ConnectionSettingsDialog';
import { ErrorState, LoadingState, PageHeader } from './common';

export function ConnectionsScreen() {
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const toast = useToast();
  const bankName = useConnectorName();
  const connections = useQuery(connectionsQuery);
  const applications = useQuery(bankApplicationsQuery);
  const syncNow = useSyncNow();
  // `null` closes the dialog; an empty string opens it on the bank list, and
  // a connector id opens that bank's flow directly.
  const [adding, setAdding] = useState<string | null>(null);
  const [managing, setManaging] = useState(false);
  const [editing, setEditing] = useState<Connection | null>(null);
  const [removing, setRemoving] = useState<Connection | null>(null);

  const remove = useMutation({
    mutationFn: (connectionId: string) =>
      call(
        api.DELETE('/api/v1/connections/{connection_id}', {
          params: { path: { connection_id: connectionId } },
        }),
      ),
    onSuccess: async () => {
      setRemoving(null);
      toast(t('connections.disconnected'));
      await queryClient.invalidateQueries({
        queryKey: connectionsQuery.queryKey,
      });
    },
  });

  const list = connections.data;
  const empty = list?.length === 0;
  const applicationName = (id: string | null | undefined) =>
    id
      ? (applications.data?.find((application) => application.id === id)
          ?.name ?? undefined)
      : undefined;
  const groups = (() => {
    if (!list) return [];
    const byApplication = new Map<string, Connection[]>();
    for (const connection of list) {
      const key = connection.application_id ?? '';
      byApplication.set(key, [...(byApplication.get(key) ?? []), connection]);
    }
    const ordered: {
      key: string;
      name?: string;
      connections: Connection[];
    }[] = [];
    const linked = [...byApplication.keys()].filter((key) => key !== '');
    linked.sort((a, b) =>
      (applicationName(a) ?? '').localeCompare(applicationName(b) ?? ''),
    );
    for (const key of linked) {
      ordered.push({
        key,
        name: applicationName(key),
        connections: byApplication.get(key) ?? [],
      });
    }
    const ungrouped = byApplication.get('');
    if (ungrouped) ordered.push({ key: '', connections: ungrouped });
    return ordered;
  })();
  const addButton = (
    <Button icon="plus" onClick={() => setAdding('')}>
      {t('connections.add.title')}
    </Button>
  );
  const manageButton = (
    <Button
      icon="key"
      variant="secondary"
      onClick={() => setManaging(true)}
    >
      {t('connections.applications.open')}
    </Button>
  );
  const hasApplications = (applications.data?.length ?? 0) > 0;

  return (
    <>
      <PageHeader
        title={t('connections.title')}
        subtitle={t('connections.subtitle')}
        actions={
          (list && !empty) || hasApplications ? (
            <>
              {hasApplications && manageButton}
              {list && !empty && addButton}
            </>
          ) : undefined
        }
      />
      {connections.isPending ? (
        <LoadingState variant="cards" />
      ) : connections.isError ? (
        <ErrorState
          error={connections.error}
          onRetry={() => void connections.refetch()}
        />
      ) : list == null ? (
        <Notice tone="info" title={t('connections.unavailableTitle')}>
          {t('connections.unavailableBody')}
        </Notice>
      ) : empty ? (
        <EmptyState
          icon="link"
          title={t('connections.emptyTitle')}
          action={addButton}
        >
          {t('connections.emptyBody')}
        </EmptyState>
      ) : (
        <div className="sd-connection-groups">
          {groups.map((group) => (
            <section key={group.key || 'ungrouped'}>
              {group.name && (
                <h2 className="label sd-muted">{group.name}</h2>
              )}
              <ul
                className="sd-connections"
                aria-label={t('connections.listLabel')}
              >
                {group.connections.map((connection) => (
                  <li key={connection.id}>
                    <ConnectionCard
                      connection={connection}
                      bank={bankName(connection.connector_id)}
                      onEdit={() => setEditing(connection)}
                      onRemove={() => {
                        remove.reset();
                        setRemoving(connection);
                      }}
                      onSetUpEnableBanking={() => setAdding(ENABLE_BANKING)}
                    />
                  </li>
                ))}
              </ul>
            </section>
          ))}
        </div>
      )}
      <AddConnectionDialog
        open={adding !== null}
        initialConnectorId={adding || undefined}
        onClose={() => setAdding(null)}
        onConnected={(id) => syncNow.mutateAsync(id)}
      />
      <ApplicationsDialog
        open={managing}
        onClose={() => setManaging(false)}
      />
      <ConnectionSettingsDialog
        connection={editing}
        bank={editing ? bankName(editing.connector_id) : ''}
        onClose={() => setEditing(null)}
      />
      <ConfirmDialog
        open={removing !== null}
        onClose={() => setRemoving(null)}
        title={t('connections.disconnectTitle', {
          bank: removing ? bankName(removing.connector_id) : '',
        })}
        confirmLabel={t('connections.disconnect')}
        cancelLabel={t('common.cancel')}
        busy={remove.isPending}
        error={
          remove.isError && (
            <Notice tone="negative" title={t('connections.disconnectFailed')}>
              {errorMessage(t, remove.error)}
            </Notice>
          )
        }
        onConfirm={() => removing && remove.mutate(removing.id)}
      >
        {t('connections.disconnectBody')}
      </ConfirmDialog>
    </>
  );
}

function ConnectionCard({
  connection,
  bank,
  onEdit,
  onRemove,
  onSetUpEnableBanking,
}: {
  connection: Connection;
  bank: string;
  onEdit: () => void;
  onRemove: () => void;
  onSetUpEnableBanking: () => void;
}) {
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const toast = useToast();
  const locale = useFormatLocale();
  const syncNow = useSyncNow();
  const { hiddenChallenges, showChallenge } = useSyncEvents();
  const running = isRunning(connection.active_job?.status);
  const titleId = `connection-${connection.id}`;
  const latest = connection.latest_job;
  const switched =
    connection.connector_id !== ENABLE_BANKING &&
    connection.source === 'enable_banking';

  const proposal = useMutation({
    mutationFn: (action: 'accept' | 'dismiss') => {
      const params = { params: { path: { connection_id: connection.id } } };
      return action === 'accept'
        ? call(
            api.POST(
              '/api/v1/connections/{connection_id}/proposal/accept',
              params,
            ),
          )
        : call(
            api.POST(
              '/api/v1/connections/{connection_id}/proposal/dismiss',
              params,
            ),
          );
    },
    onSuccess: (_, action) => {
      if (action === 'accept') toast(t('connections.proposal.switched'));
    },
    onSettled: () =>
      queryClient.invalidateQueries({ queryKey: connectionsQuery.queryKey }),
  });

  let status: string;
  if (running) status = t('connections.status.syncing');
  else if (connection.needs_user_action)
    status = t('connections.status.action');
  else if (latest?.status === 'failed' && latest.finished_at) {
    status = t('connections.status.failed', {
      at: formatDateTime(latest.finished_at, locale),
    });
  } else if (latest?.status === 'succeeded' && latest.finished_at) {
    status = t('connections.status.synced', {
      at: formatDateTime(latest.finished_at, locale),
    });
  } else status = t('connections.status.never');

  const schedule = connection.schedule?.enabled
    ? t('connections.schedule.caption', {
        schedule: intervalLabel(t, connection.schedule.interval_seconds),
      })
    : t('connections.schedule.captionOff');

  // The bank's consent runs out before the session does; the session's own
  // "action required" state stays the one that asks for a sync.
  const consent = useConsentNotice(connection.consent_valid_until);

  return (
    <Card
      title={bank}
      titleId={titleId}
      className="sd-connection"
      action={
        <Menu
          label={t('connections.moreActions', { bank })}
          items={[
            {
              label: t('connections.settings.open'),
              icon: 'pencil',
              onSelect: onEdit,
            },
            {
              label: t('connections.disconnect'),
              icon: 'close',
              danger: true,
              onSelect: onRemove,
            },
          ]}
        />
      }
    >
      <div className="sd-row">
        <Badge>
          {t(
            `connections.method.${connection.connector_id === ENABLE_BANKING ? 'enable_banking' : connection.source}`,
          )}
        </Badge>
        {connection.needs_user_action && (
          <Badge tone="warning" icon="alert">
            {t('connections.status.actionBadge')}
          </Badge>
        )}
      </div>
      <p className="body" aria-live="polite">
        {status}
      </p>
      <p className="caption sd-muted">{schedule}</p>

      {!connection.needs_user_action && consent && (
        <Notice
          tone={consent.kind === 'd14' ? 'info' : 'warning'}
          title={t('connections.consent.title', {
            bank,
            date: formatDate(consent.expiresAt.toISOString(), locale),
          })}
        >
          <p>
            {t(`connections.consent.${consent.kind}`, { days: consent.days })}
          </p>
        </Notice>
      )}

      {connection.needs_user_action && (
        <Notice tone="warning" title={t('connections.action.title', { bank })}>
          <p>{t('connections.action.body')}</p>
        </Notice>
      )}
      {connection.challenge &&
        hiddenChallenges.has(connection.challenge.id) && (
          <Notice
            tone="warning"
            title={t('connections.waiting.title', { bank })}
          >
            <div className="sd-stack">
              <p>{t('connections.waiting.body')}</p>
              <div>
                <Button
                  size="sm"
                  onClick={() =>
                    connection.challenge &&
                    showChallenge(connection.challenge.id)
                  }
                >
                  {t('connections.waiting.open')}
                </Button>
              </div>
            </div>
          </Notice>
        )}
      {connection.proposal && (
        <Notice tone="info" title={t('connections.proposal.title', { bank })}>
          <div className="sd-stack">
            <p>
              {connection.proposal.offer === 'switch'
                ? t('connections.proposal.switchBody', { bank })
                : t('connections.proposal.setUpBody', { bank })}
            </p>
            {proposal.isError && (
              <p className="sd-field__error caption">
                {errorMessage(t, proposal.error)}
              </p>
            )}
            <div className="sd-row">
              {connection.proposal.offer === 'switch' ? (
                <Button
                  size="sm"
                  loading={
                    proposal.isPending && proposal.variables === 'accept'
                  }
                  disabled={proposal.isPending}
                  onClick={() => proposal.mutate('accept')}
                >
                  {t('connections.proposal.switch')}
                </Button>
              ) : (
                <Button size="sm" onClick={onSetUpEnableBanking}>
                  {t('connections.proposal.setUp')}
                </Button>
              )}
              <Button
                size="sm"
                variant="ghost"
                loading={proposal.isPending && proposal.variables === 'dismiss'}
                disabled={proposal.isPending}
                onClick={() => proposal.mutate('dismiss')}
              >
                {t('connections.proposal.dismiss')}
              </Button>
            </div>
          </div>
        </Notice>
      )}
      {syncNow.isError && (
        <Notice tone="negative" title={t('connections.syncFailed')}>
          {errorMessage(t, syncNow.error)}
        </Notice>
      )}

      {switched ? (
        <p className="caption sd-muted">
          {t('connections.switchedNote', { bank })}
        </p>
      ) : (
        <div>
          <Button
            variant={connection.needs_user_action ? 'primary' : 'secondary'}
            icon="refresh"
            loading={running || syncNow.isPending}
            onClick={() => syncNow.mutate(connection.id)}
          >
            {running ? t('connections.syncing') : t('connections.syncNow')}
          </Button>
        </div>
      )}
    </Card>
  );
}

/**
 * Shown on every other screen while a bank waits for the member or offers
 * to switch to Enable Banking: one line that leads to the Banks screen.
 */
export function ConnectionsBanner({
  onBanksScreen,
}: {
  onBanksScreen: boolean;
}) {
  const { t } = useTranslation();
  const { data } = useQuery(connectionsQuery);
  const bankName = useConnectorName();
  if (onBanksScreen || !data) return null;
  const action = data.filter((c) => c.needs_user_action);
  const proposals = data.filter((c) => c.proposal && !c.needs_user_action);
  if (action.length === 0 && proposals.length === 0) return null;
  const first = action[0] ?? proposals[0];
  const bank = first ? bankName(first.connector_id) : '';
  return (
    <Notice
      tone="warning"
      title={
        action.length > 0
          ? t('connections.banner.actionTitle', { count: action.length, bank })
          : t('connections.banner.proposalTitle', {
              count: proposals.length,
              bank,
            })
      }
    >
      <BanksLink />
    </Notice>
  );
}

function BanksLink() {
  const { t } = useTranslation();
  return (
    <Link to="/connections" className="sd-link">
      {t('connections.banner.open')}
    </Link>
  );
}
