// SPDX-License-Identifier: AGPL-3.0-or-later
// Labels of connector credential fields: known names are translated, the
// others keep the connector's English label. A signing key can come from the
// PEM file the bank gave (read in memory) or from a paste.
import { useRef, useState, type ChangeEvent, type ReactNode } from 'react';
import { useTranslation } from 'react-i18next';
import type { CredentialField as CredentialFieldDto } from '../api/client';
import { Button } from '../components/Button';
import { TextAreaField, TextField } from '../components/Fields';

const KNOWN_FIELDS = [
  'username',
  'password',
  'pin',
  'phone',
  'phone_number',
  'aspsp_name',
  'aspsp_country',
  'application_id',
  'private_key',
] as const;
type KnownField = (typeof KNOWN_FIELDS)[number];

function isKnown(name: string): name is KnownField {
  return (KNOWN_FIELDS as readonly string[]).includes(name);
}

export function CredentialLabel({ field }: { field: CredentialFieldDto }) {
  const { t } = useTranslation();
  return (
    <>{isKnown(field.name) ? t(`credentials.${field.name}`) : field.label}</>
  );
}

/** Where Enable Banking lists the banks it supports, with their exact names. */
const ASPSPS_URL =
  'https://enablebanking.com/docs/api/reference/#get-list-of-aspsps';

function CredentialHint({ field }: { field: CredentialFieldDto }) {
  const { t } = useTranslation();
  switch (field.name) {
    case 'aspsp_name':
      return (
        <>
          {t('connections.add.aspspNameHint')}{' '}
          <a href={ASPSPS_URL} target="_blank" rel="noreferrer noopener">
            {t('connections.add.aspspNameLink')}
          </a>
        </>
      );
    case 'aspsp_country':
      return t('connections.add.aspspCountryHint');
    case 'private_key':
      return t('connections.add.pemHint');
    default:
      return undefined;
  }
}

interface CredentialFieldProps {
  field: CredentialFieldDto;
  value: string;
  error?: ReactNode;
  onChange: (value: string) => void;
}

export function CredentialField(props: CredentialFieldProps) {
  const { t } = useTranslation();
  const { field } = props;
  if (field.kind === 'signing_key') return <SigningKeyField {...props} />;
  const digits = field.kind === 'digits';
  return (
    <TextField
      label={<CredentialLabel field={field} />}
      optionalLabel={field.required ? undefined : t('forms.optional')}
      value={props.value}
      error={props.error}
      hint={<CredentialHint field={field} />}
      keepHint
      type={field.kind === 'secret' || digits ? 'password' : 'text'}
      inputMode={digits ? 'numeric' : undefined}
      maxLength={
        field.constraints.exact_length ??
        field.constraints.max_length ??
        undefined
      }
      autoComplete="off"
      spellCheck={false}
      onChange={(event) => props.onChange(event.target.value)}
    />
  );
}

function SigningKeyField({
  field,
  value,
  error,
  onChange,
}: CredentialFieldProps) {
  const { t } = useTranslation();
  // The dialog mounts this form only while open: closing it drops the picker,
  // the file and the state below. Nothing about the key outlives the form.
  const picker = useRef<HTMLInputElement>(null);
  const [fileError, setFileError] = useState<string>();
  const [fileName, setFileName] = useState<string>();
  const [pasteOpen, setPasteOpen] = useState(false);

  const read = async (event: ChangeEvent<HTMLInputElement>) => {
    const file = event.currentTarget.files?.[0];
    // Allow choosing the same file again after it was cleared.
    event.currentTarget.value = '';
    if (!file) return;
    setFileName(file.name);
    try {
      const text = await file.text();
      if (!text.trim()) {
        setFileError(t('connections.add.pemEmpty'));
        setPasteOpen(true);
        onChange('');
        return;
      }
      setFileError(undefined);
      onChange(text);
    } catch {
      setFileError(t('connections.add.pemUnreadable'));
      setPasteOpen(true);
      onChange('');
    }
  };

  return (
    <TextAreaField
      label={<CredentialLabel field={field} />}
      value={value}
      error={fileError ?? error}
      hint={<CredentialHint field={field} />}
      keepHint
      rows={4}
      hidden={!pasteOpen}
      autoComplete="off"
      spellCheck={false}
      onChange={(event) => {
        setFileError(undefined);
        setFileName(undefined);
        onChange(event.target.value);
      }}
      before={
        <>
          <Button
            variant="secondary"
            icon="key"
            block
            onClick={() => picker.current?.click()}
          >
            {t('connections.add.chooseKey')}
          </Button>
          <input
            ref={picker}
            type="file"
            hidden
            accept=".pem,.key,application/x-pem-file,text/plain"
            onChange={(event) => void read(event)}
          />
          <div className="sd-row">
            <Button
              variant="ghost"
              size="sm"
              aria-expanded={pasteOpen}
              onClick={() => setPasteOpen((open) => !open)}
            >
              {t(
                pasteOpen
                  ? 'connections.add.hidePaste'
                  : 'connections.add.pasteInstead',
              )}
            </Button>
            {fileName && (
              <span className="caption sd-muted" aria-live="polite">
                {fileName}
              </span>
            )}
          </div>
        </>
      }
    />
  );
}
