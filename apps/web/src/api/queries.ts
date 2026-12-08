// SPDX-License-Identifier: AGPL-3.0-or-later
// TanStack Query definitions for every read, shared by route guards and
// screens so both hit the same cache.
import { infiniteQueryOptions, queryOptions } from '@tanstack/react-query';
import { ApiError, api, call, type Connection, type Me } from './client';

export const metaQuery = queryOptions({
  queryKey: ['meta'],
  queryFn: () => call(api.GET('/api/v1/meta')),
  staleTime: Infinity,
});

/** The signed-in member, or `null` when signed out. */
export const meQuery = queryOptions({
  queryKey: ['me'],
  queryFn: async (): Promise<Me | null> => {
    try {
      return await call(api.GET('/api/v1/me'));
    } catch (err) {
      if (err instanceof ApiError && err.status === 401) return null;
      throw err;
    }
  },
  staleTime: 5 * 60_000,
});

export const accountsQuery = queryOptions({
  queryKey: ['accounts'],
  queryFn: () => call(api.GET('/api/v1/accounts')),
});

/** Categories the caller may pick: household + their own, not archived. */
export const categoriesQuery = queryOptions({
  queryKey: ['categories'],
  queryFn: () => call(api.GET('/api/v1/categories')),
});

/** Every category of the household, archived included. Admins only. */
export const allCategoriesQuery = queryOptions({
  queryKey: ['categories', 'manage'],
  queryFn: () => call(api.GET('/api/v1/categories/manage')),
});

/** The categorization rules the member manages. */
export const rulesQuery = queryOptions({
  queryKey: ['rules'],
  queryFn: () => call(api.GET('/api/v1/rules')),
});

/** Prefix of every budget month, for invalidation. */
export const budgetsKey = ['budgets'] as const;

/** The signed-in member's budgets for one calendar month. */
export const budgetsQuery = (year: number, month: number) =>
  queryOptions({
    queryKey: [...budgetsKey, year, month],
    queryFn: () =>
      call(
        api.GET('/api/v1/budgets', {
          params: { query: { year, month } },
        }),
      ),
    // Spending follows transactions: never serve a cached total after a
    // transaction was added or recategorized.
    staleTime: 0,
  });

/** The booked expenses a budget counts, newest first, in pages. */
export const budgetTransactionsQuery = (
  budgetId: string,
  year: number,
  month: number,
  limit = 100,
) =>
  infiniteQueryOptions({
    queryKey: ['budgets', budgetId, 'transactions', year, month, limit],
    queryFn: ({ pageParam }) => {
      const query: {
        year: number;
        month: number;
        limit: number;
        cursor?: string;
      } = { year, month, limit };
      if (pageParam) query.cursor = pageParam;
      return call(
        api.GET('/api/v1/budgets/{budget_id}/transactions', {
          params: { path: { budget_id: budgetId }, query },
        }),
      );
    },
    initialPageParam: undefined as string | undefined,
    getNextPageParam: (last) => last.next_cursor ?? undefined,
    staleTime: 0,
  });

export const accountQuery = (accountId: string) =>
  queryOptions({
    queryKey: ['accounts', accountId],
    queryFn: () =>
      call(
        api.GET('/api/v1/accounts/{account_id}', {
          params: { path: { account_id: accountId } },
        }),
      ),
  });

/** Transactions fetched at first, and added by each "Load more". */
export const TRANSACTIONS_PAGE = 100;
/** The server's largest page (`limit` is 1 to 1000). */
export const MAX_TRANSACTIONS_PAGE = 1000;

/** Prefix of every transactions page of an account, for invalidation. */
export const transactionsKey = (accountId: string) =>
  ['accounts', accountId, 'transactions'] as const;

/** The `limit` most recent transactions of an account, newest first. */
export const transactionsQuery = (
  accountId: string,
  limit: number = TRANSACTIONS_PAGE,
) =>
  queryOptions({
    queryKey: [...transactionsKey(accountId), limit],
    queryFn: () =>
      call(
        api.GET('/api/v1/accounts/{account_id}/transactions', {
          params: { path: { account_id: accountId }, query: { limit } },
        }),
      ),
  });

/** Prefix of every all-transactions page, for invalidation. */
export const allTransactionsKey = ['transactions', 'all'] as const;

/**
 * Category filter of the all-transactions list: every category, only the
 * rows with none, or one category's id.
 */
export type TransactionsFilter = 'all' | 'uncategorized' | (string & {});

/** What the all-transactions list keeps. Dates are `YYYY-MM-DD`, inclusive. */
export interface TransactionsFilters {
  category: TransactionsFilter;
  from?: string;
  to?: string;
}

/** Every visible transaction, newest first, in pages of `limit`. */
export const allTransactionsQuery = (
  filters: TransactionsFilters,
  limit: number = TRANSACTIONS_PAGE,
) =>
  infiniteQueryOptions({
    queryKey: [
      ...allTransactionsKey,
      filters.category,
      filters.from ?? '',
      filters.to ?? '',
      limit,
    ],
    queryFn: ({ pageParam }) => {
      const query: {
        limit: number;
        cursor?: string;
        category_id?: string;
        uncategorized?: boolean;
        date_from?: string;
        date_to?: string;
      } = { limit };
      if (pageParam) query.cursor = pageParam;
      if (filters.category === 'uncategorized') query.uncategorized = true;
      else if (filters.category !== 'all') query.category_id = filters.category;
      if (filters.from) query.date_from = filters.from;
      if (filters.to) query.date_to = filters.to;
      return call(api.GET('/api/v1/transactions', { params: { query } }));
    },
    initialPageParam: undefined as string | undefined,
    getNextPageParam: (last) => last.next_cursor ?? undefined,
    staleTime: 0,
  });

export const accessQuery = (accountId: string) =>
  queryOptions({
    queryKey: ['accounts', accountId, 'access'],
    queryFn: () =>
      call(
        api.GET('/api/v1/accounts/{account_id}/access', {
          params: { path: { account_id: accountId } },
        }),
      ),
  });

export const usersQuery = queryOptions({
  queryKey: ['users'],
  queryFn: () => call(api.GET('/api/v1/users')),
});

export const invitationsQuery = queryOptions({
  queryKey: ['invitations'],
  queryFn: () => call(api.GET('/api/v1/invitations')),
});

export const tokensQuery = queryOptions({
  queryKey: ['tokens'],
  queryFn: () => call(api.GET('/api/v1/tokens')),
});

/** The connectors this server offers (`503 sync_unavailable` without sync). */
export const connectorsQuery = queryOptions({
  queryKey: ['connectors'],
  queryFn: () => call(api.GET('/api/v1/connectors')),
  staleTime: 5 * 60_000,
});

/** The signed-in member's bank applications, or `null` without sync. */
export const bankApplicationsQuery = queryOptions({
  queryKey: ['bank-applications'],
  queryFn: async () => {
    try {
      return await call(api.GET('/api/v1/bank-applications'));
    } catch (err) {
      if (err instanceof ApiError && err.code === 'sync_unavailable') {
        return null;
      }
      throw err;
    }
  },
});

/**
 * The signed-in member's bank connections, or `null` when the server runs
 * without the sync engine (`503 sync_unavailable`): nothing to show then.
 */
export const connectionsQuery = queryOptions({
  queryKey: ['connections'],
  queryFn: async (): Promise<Connection[] | null> => {
    try {
      return await call(api.GET('/api/v1/connections'));
    } catch (err) {
      if (err instanceof ApiError && err.code === 'sync_unavailable') {
        return null;
      }
      throw err;
    }
  },
});
