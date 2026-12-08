// SPDX-License-Identifier: AGPL-3.0-or-later
// Every transaction the member may see, across all their accounts: one
// paged list, filterable by category, with the category editable in place.
// The rows show which account each one belongs to, since the list mixes
// them.
import {
  useInfiniteQuery,
  useMutation,
  useQuery,
  useQueryClient,
} from '@tanstack/react-query';
import { useState } from 'react';
import { useTranslation } from 'react-i18next';
import { api, call, type Transaction } from '../api/client';
import { errorMessage } from '../api/errors';
import {
  allTransactionsKey,
  allTransactionsQuery,
  accountsQuery,
  budgetsKey,
  categoriesQuery,
  transactionsKey,
  type TransactionsFilter,
} from '../api/queries';
import { Button } from '../components/Button';
import { Card, Notice } from '../components/Display';
import { SelectField, TextField } from '../components/Fields';
import { EmptyState } from '../components/States';
import { useToast } from '../components/Toast';
import { useCategoryLabel } from '../lib/categories';
import { ErrorState, LoadingState, PageHeader } from './common';
import { TransactionDialog } from './TransactionDialog';
import { TransactionsTable } from './TransactionsTable';

export function TransactionsScreen() {
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const toast = useToast();
  const label = useCategoryLabel();
  const [category, setCategory] = useState<TransactionsFilter>('all');
  const [from, setFrom] = useState('');
  const [to, setTo] = useState('');
  const [pendingId, setPendingId] = useState<string | null>(null);
  const [selected, setSelected] = useState<Transaction | null>(null);
  const [error, setError] = useState<unknown>(null);
  const categories = useQuery(categoriesQuery);
  const accounts = useQuery(accountsQuery);
  const detail = useInfiniteQuery(
    allTransactionsQuery({
      category,
      from: from || undefined,
      to: to || undefined,
    }),
  );
  const filtered = category !== 'all' || from !== '' || to !== '';

  const transactions =
    detail.data?.pages.flatMap((page) => page.transactions) ?? [];
  const accountNames = new Map(
    (accounts.data ?? []).map((account) => [account.id, account.name]),
  );
  // A read-only account's rows only show their category.
  const writable = new Set(
    (accounts.data ?? [])
      .filter((account) => account.permission !== 'read')
      .map((account) => account.id),
  );
  const selectedAccount = selected
    ? (accounts.data ?? []).find(
        (account) => account.id === selected.account_id,
      )
    : undefined;

  const recategorize = useMutation({
    mutationFn: ({
      transaction,
      categoryId,
    }: {
      transaction: Transaction;
      categoryId: string | null;
    }) =>
      call(
        api.PATCH('/api/v1/transactions/{transaction_id}', {
          params: { path: { transaction_id: transaction.id } },
          body: { category_id: categoryId },
        }),
      ),
    onMutate: ({ transaction }) => {
      setPendingId(transaction.id);
      setError(null);
    },
    onSuccess: async (_, { transaction }) => {
      toast(t('transactions.categorySaved'));
      // The filter itself may now exclude the row: walk again from page one.
      // The account's own list is invalidated too, like the dialog does.
      await Promise.all([
        queryClient.invalidateQueries({ queryKey: allTransactionsKey }),
        queryClient.invalidateQueries({
          queryKey: transactionsKey(transaction.account_id),
        }),
        queryClient.invalidateQueries({ queryKey: budgetsKey }),
      ]);
    },
    onError: (failure) => setError(failure),
    onSettled: () => setPendingId(null),
  });

  return (
    <>
      <PageHeader
        title={t('transactions.listTitle')}
        subtitle={t('transactions.listSubtitle')}
      />
      <div className="sd-card">
        <div className="sd-card__pad sd-stack">
          <SelectField
            label={t('transactions.categoryFilter')}
            value={category}
            onChange={(event) => {
              setError(null);
              setCategory(event.target.value);
            }}
          >
            <option value="all">{t('transactions.filters.all')}</option>
            <option value="uncategorized">
              {t('transactions.filters.uncategorized')}
            </option>
            {(categories.data ?? []).map((option) => (
              <option key={option.id} value={option.id}>
                {label(option)}
              </option>
            ))}
          </SelectField>
          <div className="sd-row">
            <TextField
              label={t('transactions.dateFrom')}
              type="date"
              value={from}
              max={to || undefined}
              onChange={(event) => {
                setError(null);
                setFrom(event.target.value);
              }}
            />
            <TextField
              label={t('transactions.dateTo')}
              type="date"
              value={to}
              min={from || undefined}
              onChange={(event) => {
                setError(null);
                setTo(event.target.value);
              }}
            />
          </div>
        </div>
      </div>
      {error !== null && (
        <Notice tone="negative" title={t('transactions.categoryFailed')}>
          {errorMessage(t, error)}
        </Notice>
      )}
      {detail.isPending ? (
        <LoadingState />
      ) : detail.isError ? (
        <ErrorState
          error={detail.error}
          onRetry={() => void detail.refetch()}
        />
      ) : transactions.length === 0 ? (
        <EmptyState
          icon="clock"
          title={
            filtered
              ? t('transactions.listNoMatches')
              : t('transactions.listEmpty')
          }
        >
          {filtered
            ? t('transactions.listNoMatchesBody')
            : t('transactions.listEmptyBody')}
        </EmptyState>
      ) : (
        <div className="sd-stack">
          <Card flush>
            <TransactionsTable
              transactions={transactions}
              caption={t('transactions.listCaption')}
              accountNames={accountNames}
              grouped={false}
              onSelect={setSelected}
              categoryEditor={{
                options: categories.data ?? [],
                canEdit: (transaction) => writable.has(transaction.account_id),
                onSelect: (transaction, categoryId) =>
                  recategorize.mutate({ transaction, categoryId }),
                pendingId,
              }}
            />
          </Card>
          {detail.hasNextPage && (
            <div className="sd-row">
              <Button
                variant="secondary"
                loading={detail.isFetchingNextPage}
                onClick={() => void detail.fetchNextPage()}
              >
                {t('transactions.loadMore')}
              </Button>
            </div>
          )}
        </div>
      )}
      {selected && selectedAccount && (
        <TransactionDialog
          key={selected.id}
          account={selectedAccount}
          transaction={selected}
          canWrite={selectedAccount.permission !== 'read'}
          onClose={() => setSelected(null)}
        />
      )}
    </>
  );
}
