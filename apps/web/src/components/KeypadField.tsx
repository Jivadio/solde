// SPDX-License-Identifier: AGPL-3.0-or-later
// The bank's own keypad, as a controlled field: the keys are exactly the ones
// the challenge carries, in order, and the answer is the positions clicked,
// never the digits. Shared by the 2FA dialog and by a setup flow that keeps
// the check inside its own dialog.
import { useTranslation } from 'react-i18next';
import type { CSSProperties } from 'react';
import type { Challenge } from '../api/client';
import { Button } from './Button';

/** How many positions a keypad challenge answers with. */
export const KEYPAD_LENGTH = 6;

/** The keypad a challenge carries (`keys` in on-screen order). */
export type Keypad = NonNullable<Challenge['keypad']>;

export function KeypadField({
  keypad,
  bank,
  positions,
  onChange,
}: {
  keypad: Keypad;
  bank: string;
  positions: number[];
  onChange: (positions: number[]) => void;
}) {
  const { t } = useTranslation();
  // The bank decides the layout of its own keypad; five columns is what the
  // connectors seen so far send.
  const columns = Math.max(1, keypad.columns);
  return (
    <fieldset className="sd-keypad-field">
      <legend className="heading">{t('challenge.keypadLabel')}</legend>
      <p className="caption sd-muted">{t('challenge.keypadHint', { bank })}</p>
      <div
        className="sd-keypad"
        style={{ '--sd-keypad-columns': columns } as CSSProperties}
      >
        {keypad.keys.map((key, index) => (
          <button
            key={`${index}-${key}`}
            type="button"
            className="sd-keypad__key heading"
            disabled={positions.length >= KEYPAD_LENGTH}
            onClick={() =>
              onChange(
                positions.length < KEYPAD_LENGTH
                  ? [...positions, index]
                  : positions,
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
          onClick={() => onChange([])}
        >
          {t('challenge.keypadClear')}
        </Button>
      </div>
    </fieldset>
  );
}
