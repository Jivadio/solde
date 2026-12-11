// SPDX-License-Identifier: AGPL-3.0-or-later
// La Banque Postale's connection flow. The connection needs the customer
// identifier alone; the six-digit code is asked on the bank's own shuffled
// keypad during the first sync, and an untrusted device then approves in the
// bank app. Both checks happen **inside this dialog**: the flow claims the
// connection's challenge, so the shared 2FA dialog never closes the setup
// before it is done, and keeps the member in place until the first sync ends.
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { useEffect, useRef, useState, type FormEvent, type ReactNode } from 'react';
import { useTranslation } from 'react-i18next';
import { api, call, type Connection } from '../../api/client';
import { errorMessage } from '../../api/errors';
import { connectionsQuery } from '../../api/queries';
import { Button } from '../../components/Button';
import { DialogFooter } from '../../components/Dialog';
import { Notice } from '../../components/Display';
import { KEYPAD_LENGTH, KeypadField, type Keypad } from '../../components/KeypadField';
import { useToast } from '../../components/Toast';
import { CredentialField } from '../../screens/credentials';
import { useSyncEvents } from '../../sync/SyncEvents';
import { acceptsCredential } from '../CredentialFieldsForm';
import type { ConnectionFlowProps } from '../types';

/** One answer to one check. The id is captured when the member answers, so a
 * later challenge can neither receive a previous one's positions nor show its
 * error. */
type AnswerVariables = { challengeId: string; text: string };

export function BanquePostaleFlow({
  connector,
  onBusy,
  onClose,
  onConnected,
}: ConnectionFlowProps) {
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const toast = useToast();
  const events = useSyncEvents();
  // The callbacks the cleanup and the mutations read can change between
  // renders; keep the latest in a ref so a stale closure never releases the
  // wrong claim.
  const eventsRef = useRef(events);
  useEffect(() => {
    eventsRef.current = events;
  });
  // The connection whose check this dialog owns, so the shared dialog never
  // mounts for it. Released when the flow unmounts, which lets the Banks
  // screen find the check again.
  const claimed = useRef<string | null>(null);
  useEffect(
    () => () => {
      if (claimed.current) eventsRef.current.releaseChallenge(claimed.current);
    },
    [],
  );

  const field = connector.credential_fields.find(
    (candidate) => candidate.name === 'username',
  );
  const [username, setUsername] = useState('');
  const [fieldError, setFieldError] = useState<string>();
  const [created, setCreated] = useState<Connection | null>(null);
  const [syncError, setSyncError] = useState<unknown>(null);

  const connections = useQuery(connectionsQuery);
  const current = created
    ? (connections.data?.find((connection) => connection.id === created.id) ??
      created)
    : null;
  const challenge = current?.challenge ?? null;
  const keypad = challenge?.kind === 'keypad' ? challenge.keypad : null;
  const latest = current?.latest_job;

  const begin = useMutation({
    mutationFn: async (credential: string) => {
      const connection = await call(
        api.POST('/api/v1/connections', {
          body: { connector_id: connector.id, credential },
        }),
      );
      // Claim before the first sync can raise its keypad, so the shared
      // dialog never opens on top of the setup.
      if (claimed.current && claimed.current !== connection.id) {
        eventsRef.current.releaseChallenge(claimed.current);
      }
      eventsRef.current.claimChallenge(connection.id);
      claimed.current = connection.id;
      await queryClient.invalidateQueries({
        queryKey: connectionsQuery.queryKey,
      });
      // The dialog stays open for the keypad and the approval; a failed start
      // is shown here, not only on the Banks screen.
      try {
        await onConnected(connection.id);
      } catch (error) {
        setSyncError(error);
      }
      return connection;
    },
    onMutate: () => onBusy(true),
    onSettled: () => onBusy(false),
    onSuccess: (connection) => {
      setCreated(connection);
      setUsername('');
      // The credential string held the identifier: drop the mutation's copy.
      begin.reset();
      toast(t('connections.add.done', { bank: connector.display_name }));
    },
  });

  const retry = useMutation({
    mutationFn: async () => {
      if (!created) return;
      setSyncError(null);
      try {
        await onConnected(created.id);
      } catch (error) {
        setSyncError(error);
      }
    },
    onMutate: () => onBusy(true),
    onSettled: () => onBusy(false),
  });

  const answer = useMutation({
    mutationFn: ({ challengeId, text }: AnswerVariables) =>
      call(
        api.POST('/api/v1/challenges/{challenge_id}/answer', {
          params: { path: { challenge_id: challengeId } },
          body: { answer: text },
        }),
      ),
    onMutate: () => onBusy(true),
    onSettled: () => onBusy(false),
    onSuccess: async (_answer, variables) => {
      const id = variables.challengeId;
      // Drop the answered check at once, so the same positions cannot be sent
      // twice while the refetch runs.
      queryClient.setQueryData<Connection[] | null>(
        connectionsQuery.queryKey,
        (list) =>
          list?.map((connection) =>
            connection.challenge?.id === id
              ? { ...connection, challenge: null }
              : connection,
          ) ?? list,
      );
      toast(t('challenge.sent', { bank: connector.display_name }));
      await queryClient.invalidateQueries({
        queryKey: connectionsQuery.queryKey,
      });
    },
  });

  // An error belongs to the check it was made for: a new keypad must not open
  // under the previous check's "not waiting anymore" notice.
  const answerError =
    answer.isError && answer.variables?.challengeId === challenge?.id
      ? answer.error
      : null;

  if (!field) {
    // A manifest this flow does not recognise: never send a guessed payload.
    return (
      <div className="sd-form">
        <Notice tone="negative">{t('connections.add.noFlow')}</Notice>
        <DialogFooter>
          <Button variant="ghost" onClick={onClose}>
            {t('common.cancel')}
          </Button>
        </DialogFooter>
      </div>
    );
  }

  const submit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (begin.isPending) return;
    const form = event.currentTarget;
    if (!username.trim()) {
      setFieldError(t('connections.add.fieldRequired'));
      form.querySelector<HTMLElement>('[aria-invalid="true"]')?.focus();
      return;
    }
    if (!acceptsCredential(field, username)) {
      setFieldError(t('connections.add.fieldInvalid'));
      form.querySelector<HTMLElement>('[aria-invalid="true"]')?.focus();
      return;
    }
    setFieldError(undefined);
    begin.mutate(JSON.stringify({ [field.name]: username }));
  };

  if (created) {
    const bank = connector.display_name;
    const failed = answerError && (
      <Notice tone="negative" title={t('challenge.failed')}>
        {errorMessage(t, answerError, {
          not_found: 'challenge.errors.not_found',
        })}
      </Notice>
    );
    if (challenge && keypad) {
      // Keyed by the check: the bank reshuffles the keys per challenge, so the
      // taps of a previous one must never survive into this one — an expired
      // check retried would otherwise send its old positions on a new layout.
      return (
        <KeypadStep
          key={challenge.id}
          keypad={keypad}
          bank={bank}
          pending={answer.isPending}
          answerError={failed}
          onSend={(text) => answer.mutate({ challengeId: challenge.id, text })}
          onLater={() => {
            // "Later" really defers: the shared dialog must not pop up for
            // this check; the Banks card brings it back.
            events.hideChallenge(challenge.id);
            onClose();
          }}
        />
      );
    }
    if (challenge) {
      return (
        <div className="sd-form">
          <p className="label">{t('connections.banquePostale.checkTitle')}</p>
          {failed}
          <p>{t(`challenge.intro.${challenge.kind}`, { bank })}</p>
          <p className="caption sd-muted">{t('challenge.timeout')}</p>
          <DialogFooter>
            <Button
              variant="ghost"
              onClick={() => {
                events.hideChallenge(challenge.id);
                onClose();
              }}
              disabled={answer.isPending}
            >
              {t('challenge.later')}
            </Button>
            <Button
              loading={answer.isPending}
              disabled={answer.isPending}
              autoFocus
              onClick={() =>
                answer.mutate({ challengeId: challenge.id, text: '' })
              }
            >
              {challenge.kind === 'app_approval'
                ? t('challenge.approved')
                : t('challenge.send')}
            </Button>
          </DialogFooter>
        </div>
      );
    }
    if (syncError) {
      return (
        <div className="sd-form">
          <Notice
            tone="negative"
            title={t('connections.banquePostale.syncFailed')}
          >
            {errorMessage(t, syncError)}
          </Notice>
          <DialogFooter>
            <Button
              variant="ghost"
              onClick={onClose}
              disabled={retry.isPending}
            >
              {t('common.close')}
            </Button>
            <Button
              loading={retry.isPending}
              onClick={() => retry.mutate()}
              icon="refresh"
            >
              {t('connections.banquePostale.retry')}
            </Button>
          </DialogFooter>
        </div>
      );
    }
    if (latest?.status === 'succeeded') {
      return (
        <div className="sd-form">
          <Notice
            tone="positive"
            live
            title={t('connections.banquePostale.connectedTitle')}
          >
            {t('connections.banquePostale.connectedBody')}
          </Notice>
          <DialogFooter>
            <Button onClick={onClose}>{t('common.done')}</Button>
          </DialogFooter>
        </div>
      );
    }
    if (latest?.status === 'failed') {
      return (
        <div className="sd-form">
          <Notice
            tone="negative"
            title={t('connections.banquePostale.syncFailed')}
          >
            {t('connections.banquePostale.failedBody')}
          </Notice>
          <DialogFooter>
            <Button
              variant="ghost"
              onClick={onClose}
              disabled={retry.isPending}
            >
              {t('common.close')}
            </Button>
            <Button
              loading={retry.isPending}
              onClick={() => retry.mutate()}
              icon="refresh"
            >
              {t('connections.banquePostale.retry')}
            </Button>
          </DialogFooter>
        </div>
      );
    }
    if (current?.needs_user_action) {
      return (
        <div className="sd-form">
          <Notice
            tone="warning"
            title={t('connections.banquePostale.actionTitle')}
          >
            {t('connections.banquePostale.actionBody')}
          </Notice>
          <DialogFooter>
            <Button
              variant="ghost"
              onClick={onClose}
              disabled={retry.isPending}
            >
              {t('common.close')}
            </Button>
            <Button
              loading={retry.isPending}
              onClick={() => retry.mutate()}
              icon="refresh"
            >
              {t('connections.banquePostale.retry')}
            </Button>
          </DialogFooter>
        </div>
      );
    }
    return (
      <div className="sd-form">
        <p className="label">{t('connections.banquePostale.syncing')}</p>
        <p className="caption sd-muted" aria-live="polite">
          {t('connections.banquePostale.waiting')}
        </p>
        <DialogFooter>
          <Button variant="ghost" onClick={onClose}>
            {t('challenge.later')}
          </Button>
        </DialogFooter>
      </div>
    );
  }

  return (
    <form className="sd-form" noValidate onSubmit={submit}>
      <Notice tone="info">{t('connections.add.lbpKeypad')}</Notice>
      {begin.isError && (
        <Notice tone="negative" title={t('connections.add.failed')}>
          {errorMessage(t, begin.error)}
        </Notice>
      )}
      <CredentialField
        field={field}
        value={username}
        error={fieldError}
        onChange={setUsername}
      />
      <p className="caption sd-muted">{t('connections.add.sealed')}</p>
      <DialogFooter>
        <Button variant="ghost" onClick={onClose} disabled={begin.isPending}>
          {t('common.cancel')}
        </Button>
        <Button type="submit" icon="link" loading={begin.isPending}>
          {t('connections.add.submit')}
        </Button>
      </DialogFooter>
    </form>
  );
}

/** One keypad check, with its own taps.
 *
 * Mounted with `key={challenge.id}`: the bank reshuffles the keys for every
 * check, so the taps of a previous one must never be sent against the next
 * layout — an expired check retried would click a wrong code, and the bank
 * counts a failed attempt against the member.
 */
function KeypadStep({
  keypad,
  bank,
  pending,
  answerError,
  onSend,
  onLater,
}: {
  keypad: Keypad;
  bank: string;
  pending: boolean;
  answerError: ReactNode;
  onSend: (positions: string) => void;
  onLater: () => void;
}) {
  const { t } = useTranslation();
  const [positions, setPositions] = useState<number[]>([]);
  const ready = positions.length === KEYPAD_LENGTH;
  return (
    <form
      className="sd-form"
      noValidate
      onSubmit={(event) => {
        event.preventDefault();
        if (!ready || pending) return;
        onSend(positions.join(''));
      }}
    >
      <p className="label">{t('connections.banquePostale.checkTitle')}</p>
      {answerError}
      <KeypadField
        keypad={keypad}
        bank={bank}
        positions={positions}
        onChange={setPositions}
      />
      <p className="caption sd-muted">{t('challenge.timeout')}</p>
      <DialogFooter>
        <Button variant="ghost" onClick={onLater} disabled={pending}>
          {t('challenge.later')}
        </Button>
        <Button type="submit" loading={pending} disabled={!ready}>
          {t('challenge.send')}
        </Button>
      </DialogFooter>
    </form>
  );
}
