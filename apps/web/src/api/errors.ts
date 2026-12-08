// SPDX-License-Identifier: AGPL-3.0-or-later
// API error codes -> translated messages. The server's English `message`
// is never shown: people read a sentence from the catalogue instead.
import type { TFunction } from 'i18next';
import { ApiError } from './client';

const MESSAGES = {
  already_bootstrapped: 'errors.already_bootstrapped',
  amount_out_of_range: 'errors.amount_out_of_range',
  application_in_use: 'errors.application_in_use',
  bank_unavailable: 'errors.bank_unavailable',
  category_in_use: 'errors.category_in_use',
  conflict: 'errors.conflict',
  currency_mismatch: 'errors.currency_mismatch',
  date_out_of_range: 'errors.date_out_of_range',
  duplicate_iban: 'errors.duplicate_iban',
  email_taken: 'errors.email_taken',
  enable_banking_required: 'errors.enable_banking_required',
  empty_label: 'errors.empty_label',
  empty_name: 'errors.empty_name',
  forbidden: 'errors.forbidden',
  internal: 'errors.internal',
  invalid_body: 'errors.invalid_request',
  invalid_budget_limit: 'errors.invalid_budget_limit',
  invalid_budget_period: 'errors.invalid_budget_period',
  invalid_credential: 'errors.invalid_credential',
  invalid_credentials: 'errors.invalid_credentials',
  invalid_cursor: 'errors.invalid_request',
  invalid_currency: 'errors.invalid_currency',
  invalid_date: 'errors.invalid_date',
  invalid_date_range: 'errors.invalid_date_range',
  invalid_email: 'errors.invalid_email',
  invalid_expiry: 'errors.invalid_expiry',
  invalid_iban: 'errors.invalid_iban',
  invalid_input: 'errors.invalid_request',
  invalid_interval: 'errors.invalid_interval',
  invalid_limit: 'errors.invalid_request',
  invalid_query: 'errors.invalid_request',
  invalid_setup_code: 'errors.invalid_setup_code',
  invitation_accepted: 'errors.invitation_accepted',
  json_required: 'errors.invalid_request',
  label_too_long: 'errors.label_too_long',
  last_owner: 'errors.last_owner',
  malformed_json: 'errors.invalid_request',
  method_not_allowed: 'errors.invalid_request',
  name_too_long: 'errors.name_too_long',
  network: 'errors.network',
  no_proposal: 'errors.no_proposal',
  not_a_direct_connection: 'errors.not_a_direct_connection',
  not_an_expense_category: 'errors.not_an_expense_category',
  not_found: 'errors.not_found',
  password_too_long: 'errors.password_too_long',
  password_too_short: 'errors.password_too_short',
  rate_limited: 'errors.rate_limited',
  session_required: 'errors.session_required',
  source_already_active: 'errors.source_already_active',
  sync_conflict: 'errors.sync_conflict',
  sync_unavailable: 'errors.sync_unavailable',
  unauthorized: 'errors.unauthorized',
  unknown: 'errors.unknown',
  unknown_connector: 'errors.unknown_connector',
} as const;

export type ErrorKey = (typeof MESSAGES)[keyof typeof MESSAGES];
export type ErrorCode = keyof typeof MESSAGES;

/** Every code the server documents, for tests. */
export const KNOWN_CODES = Object.keys(MESSAGES) as ErrorCode[];

/**
 * A translated message for any error. `overrides` gives a screen its own
 * sentence for a code (`not_found` on the invitation page).
 */
export function errorMessage(
  t: TFunction,
  error: unknown,
  overrides: Partial<Record<ErrorCode, ErrorKey | OverrideKey>> = {},
): string {
  const code = error instanceof ApiError ? error.code : 'unknown';
  const key =
    overrides[code as ErrorCode] ??
    MESSAGES[code as ErrorCode] ??
    MESSAGES.unknown;
  return t(key);
}

/** Screen-specific messages that may replace a generic one. */
export type OverrideKey =
  'join.errors.not_found' | 'challenge.errors.not_found';
