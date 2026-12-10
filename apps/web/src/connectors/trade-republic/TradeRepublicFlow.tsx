// SPDX-License-Identifier: AGPL-3.0-or-later
// Trade Republic's connection flow. The bank expects an international mobile
// number, so a country choice turns a national number (`07...`) into E.164
// before the credential is sealed. The security check the bank raises (a code
// or an approval in its app) is answered inside this dialog: Trade Republic's
// challenge is part of its sign-in, not a separate screen. Other connectors
// keep their own flow and their own challenge dialog.
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { flushSync } from 'react-dom';
import { useEffect, useRef, useState, type FormEvent } from 'react';
import { useTranslation } from 'react-i18next';
import { api, call, type Connection } from '../../api/client';
import { errorMessage } from '../../api/errors';
import { connectionsQuery } from '../../api/queries';
import { Button } from '../../components/Button';
import { DialogFooter } from '../../components/Dialog';
import { Notice } from '../../components/Display';
import { SelectField, TextField } from '../../components/Fields';
import { useToast } from '../../components/Toast';
import { useFormatLocale } from '../../lib/locale';
import { CredentialField } from '../../screens/credentials';
import { useSyncEvents } from '../../sync/SyncEvents';
import { acceptsCredential } from '../CredentialFieldsForm';
import type { ConnectionFlowProps } from '../types';

/** The countries Trade Republic serves, with their international dial code. */
const COUNTRIES = [
  { region: 'AT', dial: '43', trunk: true },
  { region: 'BE', dial: '32', trunk: true },
  { region: 'CH', dial: '41', trunk: true },
  { region: 'DE', dial: '49', trunk: true },
  { region: 'ES', dial: '34', trunk: false },
  { region: 'FR', dial: '33', trunk: true },
  { region: 'GB', dial: '44', trunk: false },
  { region: 'IE', dial: '353', trunk: false },
  { region: 'IT', dial: '39', trunk: false },
  { region: 'LU', dial: '352', trunk: false },
  { region: 'NL', dial: '31', trunk: true },
  { region: 'PT', dial: '351', trunk: false },
] as const;

/**
 * The country the member most likely is in, from the browser's language. A
 * browser outside the list starts on France, the common case for this
 * connector; the selector changes it.
 */
function browserRegion(): string {
  if (typeof navigator === 'undefined') return 'FR';
  const languages =
    navigator.languages.length > 0 ? navigator.languages : [navigator.language];
  for (const tag of languages) {
    try {
      const region = new Intl.Locale(tag).region;
      if (region && COUNTRIES.some((country) => country.region === region)) {
        return region;
      }
    } catch {
      // A malformed tag says nothing about the country.
    }
  }
  return 'FR';
}

function regionName(locale: string, region: string): string {
  try {
    return (
      new Intl.DisplayNames([locale], { type: 'region' }).of(region) ?? region
    );
  } catch {
    return region;
  }
}

/**
 * The international form of a mobile number: a number starting with `+` is
 * kept (separators removed), `00` becomes `+`, and a national number loses
 * its trunk `0` before the chosen dial code. A number that already carries
 * the dial code is only read that way for countries whose national mobile
 * numbers start with that trunk `0`; elsewhere the leading digits are part
 * of the national number (Italy's `39x` mobiles, for instance).
 */
export function normalizePhone(
  input: string,
  dial: string,
  trunk: boolean,
): string {
  const compact = input.replace(/[\s().\-/]/g, '');
  if (compact.startsWith('+')) return compact;
  if (compact.startsWith('00')) return `+${compact.slice(2)}`;
  if (trunk && compact.startsWith(dial)) return `+${compact}`;
  return `+${dial}${compact.replace(/^0/, '')}`;
}

/** E.164, loosely: a leading country code and 7 to 15 digits in all. */
export function validPhone(value: string): boolean {
  return /^\+[1-9]\d{6,14}$/.test(value);
}

/**
 * Drops an answered check from the cached list at once: the form must not stay
 * submittable while the refetch of the same connection is in flight.
 */
export function withoutChallenge(
  list: Connection[] | null | undefined,
  challengeId: string,
): Connection[] | null | undefined {
  return (
    list?.map((connection) =>
      connection.challenge?.id === challengeId
        ? { ...connection, challenge: null }
        : connection,
    ) ?? list
  );
}

export function TradeRepublicFlow({
  connector,
  onBusy,
  onClose,
  onConnected,
}: ConnectionFlowProps) {
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const toast = useToast();
  const locale = useFormatLocale();
  const events = useSyncEvents();
  const eventsRef = useRef(events);
  useEffect(() => {
    eventsRef.current = events;
  });
  // The connection whose security check this dialog owns, so the shared 2FA
  // dialog never mounts for it. Released when the flow unmounts, which lets
  // the check be found again on the Banks screen.
  const claimed = useRef<string | null>(null);
  useEffect(
    () => () => {
      if (claimed.current) eventsRef.current.releaseChallenge(claimed.current);
    },
    [],
  );
  const phoneField = connector.credential_fields.find(
    (field) => field.name === 'phone',
  );
  const pinField = connector.credential_fields.find(
    (field) => field.name === 'pin',
  );
  const extraFields = connector.credential_fields.filter(
    (field) => field.name !== 'phone' && field.name !== 'pin',
  );

  const [region, setRegion] = useState(browserRegion);
  const [phone, setPhone] = useState('');
  const [pin, setPin] = useState('');
  const [extras, setExtras] = useState<Record<string, string>>({});
  const [errors, setErrors] = useState<Record<string, string>>({});
  const [created, setCreated] = useState<Connection | null>(null);
  const [syncError, setSyncError] = useState<unknown>(null);
  const [code, setCode] = useState('');
  const [codeError, setCodeError] = useState<string>();

  const connections = useQuery(connectionsQuery);
  const current = created
    ? (connections.data?.find((connection) => connection.id === created.id) ??
      created)
    : null;
  const challenge = current?.challenge ?? null;
  const latest = current?.latest_job;

  const begin = useMutation({
    mutationFn: async (credential: string) => {
      const connection = await call(
        api.POST('/api/v1/connections', {
          body: { connector_id: connector.id, credential },
        }),
      );
      // Claim the connection before its first sync can raise a challenge, so
      // the shared dialog never opens on top of this one.
      if (claimed.current && claimed.current !== connection.id) {
        eventsRef.current.releaseChallenge(claimed.current);
      }
      eventsRef.current.claimChallenge(connection.id);
      claimed.current = connection.id;
      await queryClient.invalidateQueries({
        queryKey: connectionsQuery.queryKey,
      });
      // The dialog stays open for the first sync's security check; a failed
      // start is shown here instead of only on the Banks screen.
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
      setPin('');
      // The credential string held the PIN: drop the mutation's copy too.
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
    mutationFn: (variables: { id: string; text: string }) =>
      call(
        api.POST('/api/v1/challenges/{challenge_id}/answer', {
          params: { path: { challenge_id: variables.id } },
          body: { answer: variables.text },
        }),
      ),
    onMutate: () => onBusy(true),
    onSettled: () => onBusy(false),
    onSuccess: async (_data, variables) => {
      // The answer was accepted: drop the check from the cache at once, so
      // the form cannot send the same code twice while the refetch runs.
      queryClient.setQueryData<Connection[] | null>(
        connectionsQuery.queryKey,
        (list) => withoutChallenge(list, variables.id) ?? null,
      );
      setCode('');
      setCodeError(undefined);
      toast(t('challenge.sent', { bank: connector.display_name }));
      await queryClient.invalidateQueries({
        queryKey: connectionsQuery.queryKey,
      });
      // Do not keep the one-time code in the mutation's variables.
      answer.reset();
    },
  });

  if (!phoneField || !pinField) {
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
    const next: Record<string, string> = {};
    const country = COUNTRIES.find((candidate) => candidate.region === region);
    const normalized = normalizePhone(
      phone,
      country?.dial ?? '33',
      country?.trunk ?? true,
    );
    if (!phone.trim()) next.phone = t('connections.add.fieldRequired');
    else if (!validPhone(normalized)) {
      next.phone = t('connections.tradeRepublic.phoneInvalid');
    }
    if (!pin.trim()) next.pin = t('connections.add.fieldRequired');
    else if (!acceptsCredential(pinField, pin)) {
      next.pin = t('connections.add.fieldInvalid');
    }
    for (const field of extraFields) {
      const value = extras[field.name] ?? '';
      if (!value.trim()) {
        if (field.required)
          next[field.name] = t('connections.add.fieldRequired');
      } else if (!acceptsCredential(field, value)) {
        next[field.name] = t('connections.add.fieldInvalid');
      }
    }
    flushSync(() => setErrors(next));
    if (Object.keys(next).length > 0) {
      form.querySelector<HTMLElement>('[aria-invalid="true"]')?.focus();
      return;
    }
    const credential = JSON.stringify({
      [phoneField.name]: normalized,
      [pinField.name]: pin,
      ...Object.fromEntries(
        extraFields
          .map((field) => [field.name, extras[field.name] ?? ''] as const)
          .filter(([, value]) => value.trim() !== ''),
      ),
    });
    begin.mutate(credential);
  };

  if (created) {
    const bank = connector.display_name;
    const answerError = answer.isError && (
      <Notice tone="negative" title={t('challenge.failed')}>
        {errorMessage(t, answer.error, {
          not_found: 'challenge.errors.not_found',
        })}
      </Notice>
    );
    if (challenge) {
      if (challenge.kind === 'one_time_code') {
        return (
          <form
            className="sd-form"
            noValidate
            onSubmit={(event) => {
              event.preventDefault();
              if (answer.isPending) return;
              if (!code.trim()) {
                setCodeError(t('challenge.errors.codeRequired'));
                return;
              }
              answer.mutate({ id: challenge.id, text: code.trim() });
            }}
          >
            <p className="label">{t('connections.tradeRepublic.checkTitle')}</p>
            {answerError}
            <TextField
              label={t('challenge.code')}
              autoFocus
              autoComplete="one-time-code"
              inputMode="numeric"
              spellCheck={false}
              value={code}
              error={codeError}
              onChange={(event) => setCode(event.currentTarget.value)}
            />
            <p className="caption sd-muted">{t('challenge.timeout')}</p>
            <DialogFooter>
              <Button
                variant="ghost"
                onClick={() => {
                  // "Later" really defers: the shared dialog must not pop up
                  // for this check; the card's banner brings it back.
                  events.hideChallenge(challenge.id);
                  onClose();
                }}
                disabled={answer.isPending}
              >
                {t('challenge.later')}
              </Button>
              <Button
                type="submit"
                loading={answer.isPending}
                disabled={answer.isPending}
              >
                {t('challenge.send')}
              </Button>
            </DialogFooter>
          </form>
        );
      }
      if (challenge.kind === 'app_approval') {
        return (
          <div className="sd-form">
            <p className="label">{t('connections.tradeRepublic.checkTitle')}</p>
            {answerError}
            <p>{t('challenge.intro.app_approval', { bank })}</p>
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
                onClick={() => answer.mutate({ id: challenge.id, text: '' })}
              >
                {t('challenge.approved')}
              </Button>
            </DialogFooter>
          </div>
        );
      }
      return (
        <div className="sd-form">
          <Notice
            tone="warning"
            title={t('connections.tradeRepublic.checkTitle')}
          >
            {t('connections.tradeRepublic.unknownCheck')}
          </Notice>
          <DialogFooter>
            <Button variant="ghost" onClick={onClose}>
              {t('common.close')}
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
            title={t('connections.tradeRepublic.syncFailed')}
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
              {t('connections.tradeRepublic.retry')}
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
            title={t('connections.tradeRepublic.actionTitle')}
          >
            {t('connections.tradeRepublic.actionBody')}
          </Notice>
          <DialogFooter>
            <Button onClick={onClose}>{t('common.close')}</Button>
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
            title={t('connections.tradeRepublic.connectedTitle')}
          >
            {t('connections.tradeRepublic.connectedBody')}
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
            title={t('connections.tradeRepublic.syncFailed')}
          >
            {t('connections.tradeRepublic.failedBody')}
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
              {t('connections.tradeRepublic.retry')}
            </Button>
          </DialogFooter>
        </div>
      );
    }
    return (
      <div className="sd-form">
        <p className="label">{t('connections.tradeRepublic.syncing')}</p>
        <p className="caption sd-muted" aria-live="polite">
          {t('connections.tradeRepublic.waiting')}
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
      {begin.isError && (
        <Notice tone="negative" title={t('connections.add.failed')}>
          {errorMessage(t, begin.error)}
        </Notice>
      )}
      <SelectField
        label={t('connections.tradeRepublic.country')}
        hint={t('connections.tradeRepublic.countryHint')}
        value={region}
        onChange={(event) => setRegion(event.currentTarget.value)}
      >
        {COUNTRIES.map((country) => (
          <option key={country.region} value={country.region}>
            {regionName(locale, country.region)} (+{country.dial})
          </option>
        ))}
      </SelectField>
      <TextField
        label={t('connections.tradeRepublic.phone')}
        hint={t('connections.tradeRepublic.phoneHint')}
        keepHint
        type="tel"
        inputMode="tel"
        autoComplete="tel-national"
        spellCheck={false}
        value={phone}
        error={errors.phone}
        onChange={(event) => setPhone(event.currentTarget.value)}
      />
      <CredentialField
        field={pinField}
        value={pin}
        error={errors.pin}
        onChange={setPin}
      />
      {extraFields.map((field) => (
        <CredentialField
          key={field.name}
          field={field}
          value={extras[field.name] ?? ''}
          error={errors[field.name]}
          onChange={(value) =>
            setExtras((current) => ({ ...current, [field.name]: value }))
          }
        />
      ))}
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
