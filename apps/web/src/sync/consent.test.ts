// SPDX-License-Identifier: AGPL-3.0-or-later
// Renewal notice bands, at the exact thresholds and around them.
import { act, renderHook } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { useConsentNotice } from './connections';
import { consentNotice, nextConsentBoundary } from './consent';

const DAY = 24 * 60 * 60 * 1000;
const NOW = Date.UTC(2026, 11, 1, 12, 0, 0);
const at = (offsetMs: number) => new Date(NOW + offsetMs).toISOString();

describe('consentNotice', () => {
  it('has no notice without a date or with an invalid one', () => {
    expect(consentNotice(null, NOW)).toBeNull();
    expect(consentNotice(undefined, NOW)).toBeNull();
    expect(consentNotice('', NOW)).toBeNull();
    expect(consentNotice('not-a-date', NOW)).toBeNull();
  });

  it('has no notice when the date is already past', () => {
    expect(consentNotice(at(-1), NOW)).toBeNull();
    expect(consentNotice(at(0), NOW)).toBeNull();
  });

  it('has no notice when more than fourteen days remain', () => {
    expect(consentNotice(at(14 * DAY + 1), NOW)).toBeNull();
  });

  it('bands the remaining time, thresholds included', () => {
    expect(consentNotice(at(14 * DAY), NOW)?.kind).toBe('d14');
    expect(consentNotice(at(14 * DAY - 1), NOW)?.kind).toBe('d14');
    expect(consentNotice(at(3 * DAY + 1), NOW)?.kind).toBe('d14');
    expect(consentNotice(at(3 * DAY), NOW)?.kind).toBe('d3');
    expect(consentNotice(at(3 * DAY - 1), NOW)?.kind).toBe('d3');
    expect(consentNotice(at(DAY + 1), NOW)?.kind).toBe('d3');
    expect(consentNotice(at(DAY), NOW)?.kind).toBe('d0');
    expect(consentNotice(at(DAY - 1), NOW)?.kind).toBe('d0');
    expect(consentNotice(at(1), NOW)?.kind).toBe('d0');
  });

  it('rounds the remaining days up', () => {
    expect(consentNotice(at(10 * DAY), NOW)?.days).toBe(10);
    expect(consentNotice(at(9 * DAY + 1), NOW)?.days).toBe(10);
    expect(consentNotice(at(DAY - 1), NOW)?.days).toBe(1);
  });

  it('keeps the instant the bank announced', () => {
    const expiry = at(10 * DAY);
    expect(consentNotice(expiry, NOW)?.expiresAt.toISOString()).toBe(expiry);
  });
});

describe('nextConsentBoundary', () => {
  it('is the next band change after now', () => {
    const expiry = NOW + 10 * DAY;
    expect(nextConsentBoundary(new Date(expiry).toISOString(), NOW)).toBe(
      expiry - 3 * DAY,
    );
    expect(
      nextConsentBoundary(new Date(NOW + 2 * DAY).toISOString(), NOW),
    ).toBe(NOW + DAY);
  });

  it('is null without a usable date or after the last boundary', () => {
    expect(nextConsentBoundary(null, NOW)).toBeNull();
    expect(nextConsentBoundary('not-a-date', NOW)).toBeNull();
    expect(nextConsentBoundary(at(-1), NOW)).toBeNull();
  });
});

describe('useConsentNotice', () => {
  afterEach(() => {
    vi.useRealTimers();
  });

  it('judges a date that arrives later with the current clock', () => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date(NOW));
    const { result, rerender } = renderHook(
      ({ expiry }: { expiry: string | null }) => useConsentNotice(expiry),
      { initialProps: { expiry: null as string | null } },
    );
    expect(result.current).toBeNull();

    // Days later, a sync announces a consent that ends within hours.
    act(() => vi.setSystemTime(new Date(NOW + 5 * DAY)));
    rerender({
      expiry: new Date(NOW + 5 * DAY + 12 * 60 * 60 * 1000).toISOString(),
    });
    // The clock refresh on the new date runs as a task.
    act(() => vi.advanceTimersByTime(1));
    expect(result.current?.kind).toBe('d0');
  });
});
