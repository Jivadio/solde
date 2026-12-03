// SPDX-License-Identifier: AGPL-3.0-or-later
// Small helpers shared by the connection screens.
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { api, call, type Connection } from '../api/client';
import { connectionsQuery, connectorsQuery } from '../api/queries';
import { useSyncEvents } from './SyncEvents';

/** The manifest id of the Enable Banking connector. */
export const ENABLE_BANKING = 'enable-banking';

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
    onSuccess: async (job, connectionId) => {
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
      await queryClient.invalidateQueries({
        queryKey: connectionsQuery.queryKey,
      });
    },
  });
}
