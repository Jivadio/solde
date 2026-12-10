// SPDX-License-Identifier: AGPL-3.0-or-later
// Live sync state for the signed-in member (docs/api/connections.md).
//
// The provider keeps `GET /api/v1/events` open with an `EventSource` and
// writes what it hears into the connections query, so a 2FA challenge
// shows its dialog as soon as the bank asks. Without the stream (a proxy
// blocks or buffers it), polling takes over: when a sync the member
// started gets no event within `FALLBACK_AFTER_MS`, the connections are
// read again every `POLL_EVERY_MS` until its job stops running. The same
// happens for a job found running on load while the stream is down.
//
// Events carry ids and states only; the full state is always read back
// from the API, so a dropped or duplicate event costs one request.
import { useQuery, useQueryClient } from '@tanstack/react-query';
import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from 'react';
import {
  apiUrl,
  type Connection,
  type SyncEvent,
  type SyncJobStatus,
} from '../api/client';
import { budgetsKey, connectionsQuery } from '../api/queries';

/** No event for a sync the member started within this delay: poll. */
export const FALLBACK_AFTER_MS = 5_000;
/** How often the connections are read while polling. */
export const POLL_EVERY_MS = 2_000;
/** Pause before opening the stream again after the server closed it. */
export const RECONNECT_MS = 15_000;

const EVENT_NAMES: ReadonlyArray<SyncEvent['type']> = [
  'ready',
  'job',
  'challenge_raised',
  'challenge_answered',
  'challenge_expired',
  'needs_user_action',
  'source_proposal',
  'source_recovered',
  'lagged',
];

/** A job in one of these states may still raise a challenge. */
export function isRunning(status: SyncJobStatus | undefined): boolean {
  return status === 'queued' || status === 'running';
}

const isFinal = (status: SyncJobStatus) =>
  status === 'succeeded' || status === 'failed';

interface SyncEventsValue {
  /** The member started a sync on this connection: follow its job. */
  follow: (connectionId: string) => void;
  /** Challenges whose dialog the member closed (or already answered). */
  hiddenChallenges: ReadonlySet<string>;
  hideChallenge: (challengeId: string) => void;
  showChallenge: (challengeId: string) => void;
  /** Connections whose setup flow shows its own security-check step. */
  flowChallenges: ReadonlySet<string>;
  claimChallenge: (connectionId: string) => void;
  releaseChallenge: (connectionId: string) => void;
  /** Connections read again every `POLL_EVERY_MS` (no live stream). */
  polling: ReadonlySet<string>;
}

const SyncEventsContext = createContext<SyncEventsValue>({
  follow: () => {},
  hiddenChallenges: new Set(),
  hideChallenge: () => {},
  showChallenge: () => {},
  flowChallenges: new Set(),
  claimChallenge: () => {},
  releaseChallenge: () => {},
  polling: new Set(),
});

export function useSyncEvents(): SyncEventsValue {
  return useContext(SyncEventsContext);
}

function withItem<T>(set: ReadonlySet<T>, item: T): ReadonlySet<T> {
  return set.has(item) ? set : new Set(set).add(item);
}

function withoutItem<T>(set: ReadonlySet<T>, item: T): ReadonlySet<T> {
  if (!set.has(item)) return set;
  const next = new Set(set);
  next.delete(item);
  return next;
}

/**
 * The connections to poll: those the stream stayed silent about, while
 * the same job still runs. Polling stops by itself once it ends.
 */
function polled(
  list: Connection[] | null | undefined,
  fallback: ReadonlyMap<string, string | null>,
): ReadonlySet<string> {
  const ids = new Set<string>();
  for (const c of list ?? []) {
    if (!fallback.has(c.id) || !c.active_job) continue;
    const job = fallback.get(c.id);
    if (
      isRunning(c.active_job.status) &&
      (job == null || job === c.active_job.id)
    ) {
      ids.add(c.id);
    }
  }
  return ids;
}

export function SyncEventsProvider({ children }: { children: ReactNode }) {
  const queryClient = useQueryClient();
  /** Connection id -> the job (if known) the stream stayed silent about. */
  const [fallback, setFallback] = useState<ReadonlyMap<string, string | null>>(
    new Map(),
  );
  const [hiddenChallenges, setHidden] = useState<ReadonlySet<string>>(
    new Set(),
  );
  const [flowChallenges, setFlowChallenges] = useState<ReadonlySet<string>>(
    new Set(),
  );
  const connections = useQuery({
    ...connectionsQuery,
    refetchInterval: (query) =>
      polled(query.state.data, fallback).size > 0 ? POLL_EVERY_MS : false,
  });
  const polling = useMemo(
    () => polled(connections.data, fallback),
    [connections.data, fallback],
  );
  /** The stream said `ready` and has not failed since. */
  const live = useRef(false);
  /** Connection id -> when the stream last spoke about it. */
  const lastEvent = useRef(new Map<string, number>());
  /** Connection id -> the pending "did the stream answer?" check. */
  const checks = useRef(new Map<string, ReturnType<typeof setTimeout>>());

  const refresh = useCallback(
    () =>
      void Promise.all([
        queryClient.invalidateQueries({
          queryKey: connectionsQuery.queryKey,
        }),
        // A finished sync may have ingested transactions into budgets.
        queryClient.invalidateQueries({ queryKey: budgetsKey }),
      ]),
    [queryClient],
  );

  const patch = useCallback(
    (id: string, update: (connection: Connection) => Connection) =>
      queryClient.setQueryData<Connection[] | null>(
        connectionsQuery.queryKey,
        (list) => list?.map((c) => (c.id === id ? update(c) : c)) ?? list,
      ),
    [queryClient],
  );

  const handle = useCallback(
    (event: SyncEvent) => {
      if ('connection_id' in event) {
        lastEvent.current.set(event.connection_id, Date.now());
      }
      switch (event.type) {
        case 'ready':
          live.current = true;
          break;
        case 'job': {
          const { status, job_id } = event;
          patch(event.connection_id, (c) => {
            if (isFinal(status)) {
              return {
                ...c,
                active_job: null,
                challenge: null,
                needs_user_action: false,
              };
            }
            return c.active_job?.id === job_id
              ? { ...c, active_job: { ...c.active_job, status } }
              : c;
          });
          if (status === 'succeeded') {
            // New transactions and accounts may have arrived.
            void queryClient.invalidateQueries({ queryKey: ['accounts'] });
          }
          break;
        }
        case 'challenge_raised':
          patch(event.connection_id, (c) => ({
            ...c,
            challenge: event.challenge,
          }));
          break;
        case 'challenge_answered':
        case 'challenge_expired':
          patch(event.connection_id, (c) =>
            c.challenge?.id === event.challenge_id
              ? { ...c, challenge: null }
              : c,
          );
          break;
        case 'needs_user_action':
          patch(event.connection_id, (c) => ({
            ...c,
            challenge: null,
            needs_user_action: true,
            active_job: c.active_job
              ? { ...c.active_job, status: 'needs_user_action' }
              : c.active_job,
          }));
          break;
        default:
          break;
      }
      refresh();
    },
    [patch, queryClient, refresh],
  );

  // The stream, while this server syncs banks.
  const syncs = Array.isArray(connections.data);
  useEffect(() => {
    if (!syncs || typeof EventSource === 'undefined') return;
    let source: EventSource | null = null;
    let retry: ReturnType<typeof setTimeout> | undefined;
    const open = () => {
      source = new EventSource(apiUrl('/api/v1/events'));
      for (const name of EVENT_NAMES) {
        source.addEventListener(name, (message) => {
          try {
            handle(JSON.parse((message as MessageEvent<string>).data));
          } catch {
            refresh();
          }
        });
      }
      source.onerror = () => {
        live.current = false;
        // The browser retries network failures itself; an HTTP error or a
        // stream the server ended for good closes it.
        if (source?.readyState === EventSource.CLOSED) {
          retry = setTimeout(open, RECONNECT_MS);
        }
      };
    };
    open();
    return () => {
      live.current = false;
      clearTimeout(retry);
      source?.close();
    };
  }, [syncs, handle, refresh]);

  /** In `delay`, poll the connection unless the stream spoke about it. */
  const check = useCallback(
    (id: string, needsEvent: boolean) => {
      if (checks.current.has(id)) return;
      const since = Date.now();
      checks.current.set(
        id,
        setTimeout(() => {
          checks.current.delete(id);
          const heard = (lastEvent.current.get(id) ?? 0) >= since;
          if (!heard && (needsEvent || !live.current)) {
            const list = queryClient.getQueryData<Connection[] | null>(
              connectionsQuery.queryKey,
            );
            const job = list?.find((c) => c.id === id)?.active_job?.id ?? null;
            setFallback((current) => new Map(current).set(id, job));
          }
        }, FALLBACK_AFTER_MS),
      );
    },
    [queryClient],
  );

  useEffect(() => {
    const pending = checks.current;
    return () => {
      for (const timer of pending.values()) clearTimeout(timer);
      pending.clear();
    };
  }, []);

  const follow = useCallback(
    (id: string) => {
      clearTimeout(checks.current.get(id));
      checks.current.delete(id);
      check(id, true);
    },
    [check],
  );

  // Jobs found running (on load, or started elsewhere): poll them only if
  // the stream is not live.
  useEffect(() => {
    for (const c of connections.data ?? []) {
      if (isRunning(c.active_job?.status) && !polling.has(c.id)) {
        check(c.id, false);
      }
    }
  }, [connections.data, polling, check]);

  const value = useMemo<SyncEventsValue>(
    () => ({
      follow,
      hiddenChallenges,
      hideChallenge: (id) => setHidden((current) => withItem(current, id)),
      showChallenge: (id) => setHidden((current) => withoutItem(current, id)),
      flowChallenges,
      claimChallenge: (id) =>
        setFlowChallenges((current) => withItem(current, id)),
      releaseChallenge: (id) =>
        setFlowChallenges((current) => withoutItem(current, id)),
      polling,
    }),
    [follow, hiddenChallenges, flowChallenges, polling],
  );

  return (
    <SyncEventsContext.Provider value={value}>
      {children}
    </SyncEventsContext.Provider>
  );
}
