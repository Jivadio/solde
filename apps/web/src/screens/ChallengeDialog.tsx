// SPDX-License-Identifier: AGPL-3.0-or-later
// The 2FA dialog. It opens on any screen as soon as a challenge waits on
// one of the member's connections (from the event stream, or polling when
// the stream is blocked). Closing it keeps the challenge waiting: the
// Banks screen offers to open it again until the bank gives up (five
// minutes), after which the connection asks for action.
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { useState, type CSSProperties } from 'react';
import { useTranslation } from 'react-i18next';
import { api, call, type Challenge, type Connection } from '../api/client';
import { errorMessage } from '../api/errors';
import { connectionsQuery } from '../api/queries';
import { Button, buttonClass } from '../components/Button';
import { Dialog, DialogFooter } from '../components/Dialog';
import { Notice } from '../components/Display';
import { TextField } from '../components/Fields';
import { Icon } from '../components/Icon';
import { useToast } from '../components/Toast';
import { useConnectorName } from '../sync/connections';
import { useSyncEvents } from '../sync/SyncEvents';
import { useForm } from './common';

/** Shows the first waiting challenge the member has not put aside. */
export function ChallengePrompt() {
  const { data } = useQuery(connectionsQuery);
  const { hiddenChallenges, flowChallenges } = useSyncEvents();
  const connection = data?.find(
    (c) =>
      c.challenge &&
      !hiddenChallenges.has(c.challenge.id) &&
      !flowChallenges.has(c.id),
  );
  if (!connection?.challenge) return null;
  return (
    <ChallengeDialog
      key={connection.challenge.id}
      connection={connection}
      challenge={connection.challenge}
    />
  );
}

interface AnswerValues extends Record<string, string> {
  answer: string;
}

function ChallengeDialog({
  connection,
  challenge,
}: {
  connection: Connection;
  challenge: Challenge;
}) {
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const toast = useToast();
  const bankName = useConnectorName();
  const { hideChallenge } = useSyncEvents();
  const bank = bankName(connection.connector_id);
  const keypad = challenge.kind === 'keypad' ? challenge.keypad : null;
  // The bank decides the layout of its own keypad; five columns is what the
  // connectors seen so far send.
  const keypadColumns = Math.max(1, keypad?.columns ?? 5);
  // The keypad sends clicked positions, never digits: six of them, one per
  // code digit. Positions are indexes into the key list the bank sent.
  const [positions, setPositions] = useState<number[]>([]);
  const keypadReady = positions.length === 6;
  const needsText =
    challenge.kind !== 'app_approval' && challenge.kind !== 'keypad';

  const answer = useMutation({
    mutationFn: (text: string) =>
      call(
        api.POST('/api/v1/challenges/{challenge_id}/answer', {
          params: { path: { challenge_id: challenge.id } },
          body: { answer: text },
        }),
      ),
    onSuccess: async () => {
      hideChallenge(challenge.id);
      queryClient.setQueryData<Connection[] | null>(
        connectionsQuery.queryKey,
        (list) =>
          list?.map((c) =>
            c.challenge?.id === challenge.id ? { ...c, challenge: null } : c,
          ) ?? list,
      );
      toast(t('challenge.sent', { bank }));
      await queryClient.invalidateQueries({
        queryKey: connectionsQuery.queryKey,
      });
    },
  });

  const form = useForm<AnswerValues>({ answer: '' }, (v) =>
    needsText && !v.answer.trim()
      ? {
          answer:
            challenge.kind === 'redirect'
              ? t('challenge.errors.addressRequired')
              : t('challenge.errors.codeRequired'),
        }
      : {},
  );

  return (
    <Dialog
      open
      onClose={() => hideChallenge(challenge.id)}
      busy={answer.isPending}
      title={t('challenge.title', { bank })}
      description={t(`challenge.intro.${challenge.kind}`, { bank })}
    >
      <form
        className="sd-dialog__body sd-form"
        noValidate
        onSubmit={(event) => {
          event.preventDefault();
          if (keypad) {
            if (!keypadReady || answer.isPending) return;
            answer.mutate(positions.join(''));
            return;
          }
          form.handleSubmit((v) =>
            answer.mutate(needsText ? v.answer.trim() : ''),
          )(event);
        }}
      >
        {answer.isError && (
          <Notice tone="negative" title={t('challenge.failed')}>
            {errorMessage(t, answer.error, {
              not_found: 'challenge.errors.not_found',
            })}
          </Notice>
        )}
        {challenge.kind === 'redirect' && challenge.url && (
          <p>
            {/* Opened by the member, never on their behalf. */}
            <a
              className={buttonClass('secondary')}
              href={challenge.url}
              target="_blank"
              rel="noreferrer noopener"
            >
              <Icon name="arrow-up-right" size={18} />
              {t('challenge.openBank', { bank })}
            </a>
          </p>
        )}
        {challenge.kind === 'one_time_code' && (
          <TextField
            label={t('challenge.code')}
            autoComplete="one-time-code"
            inputMode="numeric"
            spellCheck={false}
            {...form.bind('answer')}
          />
        )}
        {challenge.kind === 'redirect' && (
          <TextField
            label={t('challenge.address')}
            hint={t('challenge.addressHint', { bank })}
            type="url"
            autoComplete="off"
            spellCheck={false}
            {...form.bind('answer')}
          />
        )}
        {keypad && (
          <fieldset className="sd-keypad-field">
            <legend className="heading">{t('challenge.keypadLabel')}</legend>
            <p className="caption sd-muted">
              {t('challenge.keypadHint', { bank })}
            </p>
            <div
              className="sd-keypad"
              style={{ '--sd-keypad-columns': keypadColumns } as CSSProperties}
            >
              {keypad.keys.map((key, index) => (
                <button
                  key={`${index}-${key}`}
                  type="button"
                  className="sd-keypad__key heading"
                  disabled={positions.length >= 6}
                  onClick={() =>
                    setPositions((current) =>
                      current.length < 6 ? [...current, index] : current,
                    )
                  }
                >
                  {key}
                </button>
              ))}
            </div>
            <div className="sd-keypad__progress" aria-live="polite">
              <span className="caption sd-muted">
                {t('challenge.keypadProgress', { count: positions.length })}
              </span>
              <Button
                variant="ghost"
                size="sm"
                type="button"
                disabled={positions.length === 0}
                onClick={() => setPositions([])}
              >
                {t('challenge.keypadClear')}
              </Button>
            </div>
          </fieldset>
        )}
        <p className="caption sd-muted">{t('challenge.timeout')}</p>
        <DialogFooter>
          <Button
            variant="ghost"
            onClick={() => hideChallenge(challenge.id)}
            disabled={answer.isPending}
          >
            {t('challenge.later')}
          </Button>
          <Button
            type="submit"
            loading={answer.isPending}
            disabled={keypad !== null && !keypadReady}
            data-autofocus={needsText ? undefined : true}
          >
            {challenge.kind === 'app_approval'
              ? t('challenge.approved')
              : t('challenge.send')}
          </Button>
        </DialogFooter>
      </form>
    </Dialog>
  );
}
