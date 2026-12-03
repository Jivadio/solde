// SPDX-License-Identifier: AGPL-3.0-or-later
// Renewal notices for a bank consent the bank said will stop working.

const DAY_MS = 24 * 60 * 60 * 1000;

/** A renewal notice for a consent the bank announced will expire. */
export interface ConsentNotice {
  /** The band the remaining time falls in. */
  kind: 'd14' | 'd3' | 'd0';
  /** When the bank said the consent stops working. */
  expiresAt: Date;
  /** Whole days still granted, rounded up (1 to 14). */
  days: number;
}

/**
 * The renewal notice for a consent expiry the bank announced, or `null`
 * when there is none: no date, an invalid one, more than fourteen days
 * left, or a date already past. A past date on a healthy session means the
 * bank gave no usable date, and the session's own state reports expiry.
 */
export function consentNotice(
  consentValidUntil: string | null | undefined,
  now: number = Date.now(),
): ConsentNotice | null {
  if (!consentValidUntil) return null;
  const expiresAt = new Date(consentValidUntil);
  const remaining = expiresAt.getTime() - now;
  if (Number.isNaN(remaining) || remaining <= 0) return null;
  const days = Math.ceil(remaining / DAY_MS);
  if (remaining <= DAY_MS) return { kind: 'd0', expiresAt, days };
  if (remaining <= 3 * DAY_MS) return { kind: 'd3', expiresAt, days };
  if (remaining <= 14 * DAY_MS) return { kind: 'd14', expiresAt, days };
  return null;
}

/** The next instant at which `consentNotice` starts or stops a band. */
export function nextConsentBoundary(
  consentValidUntil: string | null | undefined,
  now: number,
): number | null {
  if (!consentValidUntil) return null;
  const expiry = new Date(consentValidUntil).getTime();
  if (Number.isNaN(expiry)) return null;
  const boundaries = [
    expiry - 14 * DAY_MS,
    expiry - 3 * DAY_MS,
    expiry - DAY_MS,
    expiry,
  ].filter((at) => at > now);
  return boundaries.length > 0 ? Math.min(...boundaries) : null;
}
