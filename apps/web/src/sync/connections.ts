// SPDX-License-Identifier: AGPL-3.0-or-later
// Small helpers shared by the connection screens.
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { useEffect, useState } from 'react';
import { api, call, type Connection } from '../api/client';
import { connectionsQuery, connectorsQuery } from '../api/queries';
import {
  type ConsentNotice,
  consentNotice,
  nextConsentBoundary,
} from './consent';
import { useSyncEvents } from './SyncEvents';

/** The manifest id of the Enable Banking connector. */
export const ENABLE_BANKING = 'enable-banking';

/**
 * The renewal notice of a connection, recomputed when the next threshold is
 * crossed while the screen stays open (no polling).
 */
export function useConsentNotice(
  consentValidUntil: string | null | undefined,
): ConsentNotice | null {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    // A date can arrive after the mount (a sync or the event stream). Refresh
    // the clock as a task, so the judgement never uses the mount's time.
    const timer = setTimeout(() => setNow(Date.now()), 0);
    return () => clearTimeout(timer);
  }, [consentValidUntil]);
  useEffect(() => {
    // Re-render at each band change, then arm the next one; no polling.
    let timer: ReturnType<typeof setTimeout> | undefined;
    const schedule = () => {
      const next = nextConsentBoundary(consentValidUntil, Date.now());
      if (next === null) return;
      // setTimeout overflows past ~24.8 days; the furthest band is fourteen
      // days before the expiry, but the announcement can be months away.
      const delay = Math.min(next - Date.now(), 2_147_000_000);
      timer = setTimeout(() => {
        setNow(Date.now());
        schedule();
      }, delay);
    };
    schedule();
    return () => clearTimeout(timer);
  }, [consentValidUntil]);
  return consentNotice(consentValidUntil, now);
}

/** Brand names by connector id; the id itself until they load. */
export function useConnectorName(): (connectorId: string) => string {
  const connectors = useQuery(connectorsQuery);
  return (connectorId) =>
    connectors.data?.find((c) => c.id === connectorId)?.display_name ??
    connectorId;
}

/**
 * Syncs a connection now, from the session (interactive: the bank may ask
 * for 2FA), and follows its job.
 */
export function useSyncNow() {
  const queryClient = useQueryClient();
  const { follow } = useSyncEvents();
  return useMutation({
    mutationFn: (connectionId: string) =>
      call(
        api.POST('/api/v1/connections/{connection_id}/sync', {
          params: { path: { connection_id: connectionId } },
        }),
      ),
    onSuccess: (job, connectionId) => {
      queryClient.setQueryData<Connection[] | null>(
        connectionsQuery.queryKey,
        (list) =>
          list?.map((c) =>
            c.id === connectionId
              ? {
                  ...c,
                  active_job: job,
                  needs_user_action: job.status === 'needs_user_action',
                }
              : c,
          ) ?? list,
      );
      follow(connectionId);
      // Refreshed in the background: the flow that awaits this mutation must
      // not stay busy while the stream is slow.
      void queryClient.invalidateQueries({
        queryKey: connectionsQuery.queryKey,
      });
    },
  });
}
