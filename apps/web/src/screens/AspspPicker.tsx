// SPDX-License-Identifier: AGPL-3.0-or-later
// The bank fields of an aggregator application: load the banks it can connect
// (GET /aspsps, through the server) and pick one, or type it by hand when the
// list cannot be loaded.
import { useEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { api, call, type CredentialField } from '../api/client';
import { errorMessage } from '../api/errors';
import { Button } from '../components/Button';
import { Notice } from '../components/Display';
import { SelectField } from '../components/Fields';
import {
  CredentialField as CredentialInput,
  CredentialLabel,
} from './credentials';

interface Bank {
  name: string;
  country: string;
}

export function AspspPicker({
  connectorId,
  applicationId,
  credential,
  ready,
  nameField,
  countryField,
  name,
  country,
  nameError,
  countryError,
  onChange,
  onBusy,
}: {
  connectorId: string;
  /** A stored application: its server-side key lists the banks. */
  applicationId?: string;
  /** The other form fields as one JSON blob, used for this lookup only. */
  credential: string;
  /** Every other field is filled: the lookup has what it needs. */
  ready: boolean;
  nameField: CredentialField;
  countryField: CredentialField;
  name: string;
  country: string;
  nameError?: string;
  countryError?: string;
  onChange: (field: string, value: string) => void;
  /** Tells the form to disable Connect while the bank list loads. */
  onBusy: (busy: boolean) => void;
}) {
  const { t } = useTranslation();
  const [banks, setBanks] = useState<Bank[]>();
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<unknown>();
  const [manual, setManual] = useState(false);
  // What the last lookup ran for: a stored application, or the typed
  // application fields. Editing either fetches again; typing a bank does not.
  const key = applicationId ? `application:${applicationId}` : credential;
  const attempted = useRef<string>();
  // A newer lookup owns the form: an old response must not overwrite it.
  const generation = useRef(0);

  const load = async () => {
    const current = ++generation.current;
    attempted.current = key;
    setLoading(true);
    onBusy(true);
    setError(undefined);
    // The list belongs to the previous application until the new one answers.
    setBanks(undefined);
    try {
      const list = applicationId
        ? await call(
            api.POST('/api/v1/bank-applications/{application_id}/aspsps', {
              params: { path: { application_id: applicationId } },
              body: { country: null },
            }),
          )
        : await call(
            api.POST('/api/v1/connectors/{connector_id}/aspsps', {
              params: { path: { connector_id: connectorId } },
              body: { credential },
            }),
          );
      if (generation.current !== current) return;
      setBanks(list);
      setManual(list.length === 0);
      // Keep a choice that is still offered; otherwise start from the first
      // country when there is only one (the common case).
      const countries = [...new Set(list.map((bank) => bank.country))].sort();
      const nextCountry = countries.includes(country)
        ? country
        : countries.length === 1
          ? (countries[0] ?? '')
          : '';
      const nextName = list.some(
        (bank) => bank.country === nextCountry && bank.name === name,
      )
        ? name
        : '';
      onChange(countryField.name, nextCountry);
      onChange(nameField.name, nextName);
    } catch (failure) {
      if (generation.current !== current) return;
      setError(failure);
      // The list is the only way to the dropdowns: fall back to typing.
      setManual(true);
    } finally {
      if (generation.current === current) {
        setLoading(false);
        onBusy(false);
      }
    }
  };

  // Keep the latest closure without making the auto-load effect depend on
  // every form value.
  const latestLoad = useRef(load);
  useEffect(() => {
    latestLoad.current = load;
  });

  useEffect(() => {
    // A different application starts over, even after a failed lookup or a
    // detour through manual entry.
    if (attempted.current === undefined || attempted.current === key) {
      return;
    }
    setManual(false);
    setError(undefined);
  }, [key]);

  useEffect(() => {
    if (!ready || manual || loading) return;
    if (attempted.current === key) return;
    // A short pause: the member is usually still typing the application id
    // or pasting the key when the form first becomes ready.
    const timer = window.setTimeout(() => {
      void latestLoad.current();
    }, 250);
    return () => window.clearTimeout(timer);
  }, [key, ready, manual, loading]);

  const countries = banks
    ? [...new Set(banks.map((bank) => bank.country))].sort()
    : [];
  const loaded = banks ?? [];
  const names = loaded
    .filter((bank) => bank.country === country)
    .map((bank) => bank.name)
    .sort();
  const choose = banks !== undefined && !manual;

  return (
    <>
      <p className="caption sd-muted">
        {t(
          applicationId
            ? 'connections.add.applicationBanksHint'
            : 'connections.add.banksHint',
        )}
      </p>
      <div className="sd-row">
        <Button
          variant="secondary"
          loading={loading}
          disabled={!ready}
          onClick={() => void load()}
        >
          {t('connections.add.loadBanks')}
        </Button>
        {(!manual || (banks !== undefined && banks.length > 0)) && (
          <Button
            variant="ghost"
            size="sm"
            aria-pressed={manual}
            disabled={loading}
            onClick={() => setManual(!manual)}
          >
            {t(
              manual
                ? 'connections.add.chooseFromList'
                : 'connections.add.typeManually',
            )}
          </Button>
        )}
      </div>
      {error !== undefined && (
        <Notice tone="negative" title={t('connections.add.banksFailed')}>
          {errorMessage(t, error)}
        </Notice>
      )}
      {banks === undefined && !manual ? null : choose ? (
        <>
          <SelectField
            label={<CredentialLabel field={countryField} />}
            value={country}
            error={countryError}
            onChange={(event) => {
              const next = event.target.value;
              onChange(countryField.name, next);
              // A bank of another country would be a wrong pair.
              if (
                !loaded.some(
                  (bank) => bank.country === next && bank.name === name,
                )
              ) {
                onChange(nameField.name, '');
              }
            }}
          >
            <option value="">{t('connections.add.chooseCountry')}</option>
            {countries.map((code) => (
              <option key={code} value={code}>
                {code}
              </option>
            ))}
          </SelectField>
          <SelectField
            label={<CredentialLabel field={nameField} />}
            value={name}
            error={nameError}
            disabled={country === ''}
            onChange={(event) => onChange(nameField.name, event.target.value)}
          >
            <option value="">
              {country === ''
                ? t('connections.add.chooseCountryFirst')
                : t('connections.add.chooseBank')}
            </option>
            {names.map((bank) => (
              <option key={bank} value={bank}>
                {bank}
              </option>
            ))}
          </SelectField>
        </>
      ) : (
        <>
          <CredentialInput
            field={countryField}
            value={country}
            error={countryError}
            onChange={(value) => onChange(countryField.name, value)}
          />
          <CredentialInput
            field={nameField}
            value={name}
            error={nameError}
            onChange={(value) => onChange(nameField.name, value)}
          />
        </>
      )}
    </>
  );
}
