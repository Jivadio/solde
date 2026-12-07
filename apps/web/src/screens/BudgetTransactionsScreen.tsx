// SPDX-License-Identifier: AGPL-3.0-or-later
// The booked expenses a budget counts: its category, month and currency, on
// the accounts the member can see. Reached by clicking a budget row.
import { useInfiniteQuery, useQuery } from '@tanstack/react-query';
import { useTranslation } from 'react-i18next';
import { accountsQuery, budgetTransactionsQuery } from '../api/queries';
import { BudgetGauge } from '../components/BudgetGauge';
import { Button } from '../components/Button';
import { EmptyState } from '../components/States';
import { useCategoryLabel } from '../lib/categories';
import { formatMonth } from '../lib/dates';
import { useFormatLocale } from '../lib/locale';
import { ErrorState, LoadingState, PageHeader } from './common';
import { TransactionsTable } from './TransactionsTable';

export function BudgetTransactionsScreen({
  budgetId,
  year,
  month,
}: {
  budgetId: string;
  year: number;
  month: number;
}) {
  const { t } = useTranslation();
  const locale = useFormatLocale();
  const label = useCategoryLabel();
  const detail = useInfiniteQuery(
    budgetTransactionsQuery(budgetId, year, month),
  );
  const accounts = useQuery(accountsQuery);

  const accountNames = new Map(
    (accounts.data ?? []).map((account) => [account.id, account.name]),
  );
  const budget = detail.data?.pages[0]?.budget;
  const transactions =
    detail.data?.pages.flatMap((page) => page.transactions) ?? [];
  const title = budget ? label(budget.category) : t('budgets.title');

  return (
    <>
      <PageHeader
        title={title}
        subtitle={
          budget
            ? t('budgets.transactionsSubtitle', {
                currency: budget.currency,
                month: formatMonth(budget.year, budget.month, locale),
              })
            : undefined
        }
        back={{ to: '/budgets', label: t('budgets.back') }}
      />
      {detail.isPending ? (
        <LoadingState />
      ) : detail.isError ? (
        <ErrorState
          error={detail.error}
          onRetry={() => void detail.refetch()}
        />
      ) : (
        <div className="sd-stack">
          <div className="sd-card">
            <div className="sd-card__pad">
              {budget && (
                <BudgetGauge
                  label={label(budget.category)}
                  spent={budget.spent_minor}
                  limit={budget.limit_minor}
                  currency={budget.currency}
                  digits={budget.minor_digits}
                  archived={budget.category.archived}
                />
              )}
            </div>
          </div>
          {transactions.length === 0 ? (
            <EmptyState
              icon="chart"
              title={t('budgets.noTransactions')}
            >
              {t('budgets.noTransactionsBody')}
            </EmptyState>
          ) : (
            <>
              <div className="sd-card sd-card--flush">
                <TransactionsTable
                  transactions={transactions}
                  caption={t('budgets.transactionsCaption')}
                  accountNames={accountNames}
                  grouped={false}
                />
              </div>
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
            </>
          )}
        </div>
      )}
    </>
  );
}
