// SPDX-License-Identifier: AGPL-3.0-or-later
// Monthly budgets: one limit per category, measured on the accounts the
// member can see. The API does the exact sum; this screen only formats it.
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { Link } from '@tanstack/react-router';
import { useState } from 'react';
import { useTranslation } from 'react-i18next';
import { api, call, type Budget, type Category } from '../api/client';
import { errorMessage } from '../api/errors';
import { budgetsKey, budgetsQuery, categoriesQuery } from '../api/queries';
import { BudgetGauge } from '../components/BudgetGauge';
import { Button } from '../components/Button';
import { ConfirmDialog, Dialog, DialogFooter } from '../components/Dialog';
import { Notice } from '../components/Display';
import { SelectField, TextField } from '../components/Fields';
import { Menu } from '../components/Menu';
import { EmptyState } from '../components/States';
import { useToast } from '../components/Toast';
import { useCategoryLabel } from '../lib/categories';
import { formatMonth } from '../lib/dates';
import { useFormatLocale } from '../lib/locale';
import { minorToDecimalString, parseAmount } from '../lib/money';
import { ErrorState, LoadingState, PageHeader } from './common';

/** The reference currency the UI creates budgets in; the API accepts others. */
const REFERENCE_CURRENCY = 'EUR';
const REFERENCE_DIGITS = 2;

function shiftMonth(year: number, month: number, delta: number) {
  const date = new Date(Date.UTC(year, month - 1 + delta, 1));
  return { year: date.getUTCFullYear(), month: date.getUTCMonth() + 1 };
}

function daysLeft(year: number, month: number): number | undefined {
  const now = new Date();
  if (now.getFullYear() !== year || now.getMonth() + 1 !== month) {
    return undefined;
  }
  const days = new Date(year, month, 0).getDate();
  return Math.max(0, days - now.getDate());
}

function BudgetDialog({
  open,
  budget,
  categories,
  year,
  month,
  onClose,
}: {
  open: boolean;
  budget?: Budget;
  categories: Category[];
  year: number;
  month: number;
  onClose: () => void;
}) {
  const { t } = useTranslation();
  const locale = useFormatLocale();
  const queryClient = useQueryClient();
  const toast = useToast();
  const label = useCategoryLabel();
  const [categoryId, setCategoryId] = useState(
    budget?.category.id ?? categories[0]?.id ?? '',
  );
  const chosenCategory = categoryId || categories[0]?.id || '';
  const [amount, setAmount] = useState(
    budget ? minorToDecimalString(budget.limit_minor, budget.minor_digits) : '',
  );
  const [error, setError] = useState<string | null>(null);
  const digits = budget?.minor_digits ?? REFERENCE_DIGITS;

  const save = useMutation({
    mutationFn: async () => {
      const parsed = parseAmount(amount, {
        locale,
        digits,
      });
      if (!parsed.ok || parsed.minor <= 0) {
        throw new Error(t('budgets.errors.amountRequired'));
      }
      if (budget) {
        return call(
          api.PATCH('/api/v1/budgets/{budget_id}', {
            params: { path: { budget_id: budget.id } },
            body: { limit_minor: parsed.minor, year, month },
          }),
        );
      }
      return call(
        api.POST('/api/v1/budgets', {
          body: {
            category_id: chosenCategory,
            limit_minor: parsed.minor,
            year,
            month,
          },
        }),
      );
    },
    onSuccess: async () => {
      await queryClient.invalidateQueries({ queryKey: budgetsKey });
      toast(budget ? t('budgets.updated') : t('budgets.created'));
      onClose();
    },
  });

  return (
    <Dialog
      open={open}
      onClose={onClose}
      busy={save.isPending}
      title={budget ? t('budgets.editTitle') : t('budgets.addTitle')}
      description={formatMonth(year, month, locale)}
    >
      <form
        className="sd-dialog__body sd-form"
        noValidate
        onSubmit={(event) => {
          event.preventDefault();
          setError(null);
          const parsed = parseAmount(amount, {
            locale,
            digits,
          });
          if (!parsed.ok || parsed.minor <= 0) {
            setError(t('budgets.errors.amountRequired'));
            return;
          }
          if (!budget && !chosenCategory) {
            setError(t('budgets.errors.categoryRequired'));
            return;
          }
          save.mutate();
        }}
      >
        {(error != null || save.isError) && (
          <Notice
            tone="negative"
            title={budget ? t('budgets.editFailed') : t('budgets.addFailed')}
          >
            {error ?? errorMessage(t, save.error)}
          </Notice>
        )}
        {budget ? (
          <p className="body">
            {label(budget.category)}
            {' · '}
            {budget.currency}
          </p>
        ) : (
          <SelectField
            label={t('budgets.category')}
            value={chosenCategory}
            onChange={(event) => setCategoryId(event.target.value)}
          >
            {categories.map((category) => (
              <option key={category.id} value={category.id}>
                {label(category)}
              </option>
            ))}
          </SelectField>
        )}
        <TextField
          label={t('budgets.limit')}
          hint={t('budgets.limitHint', {
            currency: budget?.currency ?? REFERENCE_CURRENCY,
          })}
          inputMode="decimal"
          autoComplete="off"
          value={amount}
          onChange={(event) => setAmount(event.target.value)}
        />
        <DialogFooter>
          <Button variant="ghost" onClick={onClose} disabled={save.isPending}>
            {t('common.cancel')}
          </Button>
          <Button type="submit" loading={save.isPending}>
            {t('common.done')}
          </Button>
        </DialogFooter>
      </form>
    </Dialog>
  );
}

function BudgetRow({
  budget,
  year,
  month,
  onEdit,
  onDelete,
}: {
  budget: Budget;
  year: number;
  month: number;
  onEdit: () => void;
  onDelete: () => void;
}) {
  const { t } = useTranslation();
  const label = useCategoryLabel();
  return (
    <div className="sd-card">
      <div className="sd-card__pad sd-budget-card">
        <Link
          to="/budgets/$budgetId/transactions"
          params={{ budgetId: budget.id }}
          search={{ year, month }}
          className="sd-budget-card__link"
          aria-label={t('budgets.viewTransactions', {
            category: label(budget.category),
          })}
        >
          <BudgetGauge
            label={label(budget.category)}
            spent={budget.spent_minor}
            limit={budget.limit_minor}
            currency={budget.currency}
            digits={budget.minor_digits}
            daysLeft={daysLeft(year, month)}
            archived={budget.category.archived}
          />
        </Link>
        <Menu
          label={t('common.actions')}
          items={[
            { label: t('budgets.edit'), icon: 'pencil', onSelect: onEdit },
            {
              label: t('common.delete'),
              icon: 'close',
              danger: true,
              onSelect: onDelete,
            },
          ]}
        />
      </div>
    </div>
  );
}

export function BudgetsScreen() {
  const { t } = useTranslation();
  const locale = useFormatLocale();
  const queryClient = useQueryClient();
  const toast = useToast();
  const now = new Date();
  const [period, setPeriod] = useState({
    year: now.getFullYear(),
    month: now.getMonth() + 1,
  });
  const [adding, setAdding] = useState(false);
  const [editing, setEditing] = useState<Budget | null>(null);
  const [deleting, setDeleting] = useState<Budget | null>(null);

  const budgets = useQuery(budgetsQuery(period.year, period.month));
  const categories = useQuery(categoriesQuery);
  const expenseCategories = (categories.data ?? []).filter(
    (category) => category.kind === 'expense' && !category.archived,
  );
  const budgetedCategories = new Set(
    (budgets.data ?? []).map((budget) => budget.category.id),
  );
  const availableCategories = expenseCategories.filter(
    (category) => !budgetedCategories.has(category.id),
  );

  const remove = useMutation({
    mutationFn: (budget: Budget) =>
      call(
        api.DELETE('/api/v1/budgets/{budget_id}', {
          params: { path: { budget_id: budget.id } },
        }),
      ),
    onSuccess: async () => {
      setDeleting(null);
      toast(t('budgets.deleted'));
      await queryClient.invalidateQueries({ queryKey: budgetsKey });
    },
  });

  const addButton = (
    <Button
      icon="plus"
      onClick={() => setAdding(true)}
      disabled={availableCategories.length === 0}
    >
      {t('budgets.add')}
    </Button>
  );

  const go = (delta: number) =>
    setPeriod((current) => shiftMonth(current.year, current.month, delta));

  return (
    <>
      <PageHeader
        title={t('budgets.title')}
        subtitle={t('budgets.subtitle')}
        actions={addButton}
      />
      <div className="sd-row sd-spread">
        <Button
          variant="ghost"
          size="sm"
          onClick={() => go(-1)}
        >
          {t('budgets.previousMonth')}
        </Button>
        <h2 className="heading" aria-live="polite">
          {formatMonth(period.year, period.month, locale)}
        </h2>
        <Button
          variant="ghost"
          size="sm"
          onClick={() => go(1)}
        >
          {t('budgets.nextMonth')}
        </Button>
      </div>
      {budgets.isPending ? (
        <LoadingState />
      ) : budgets.isError ? (
        <ErrorState
          error={budgets.error}
          onRetry={() => void budgets.refetch()}
        />
      ) : budgets.data.length === 0 ? (
        <EmptyState icon="chart" title={t('budgets.empty')} action={addButton}>
          {t('budgets.emptyBody')}
        </EmptyState>
      ) : (
        <div className="sd-stack">
          {budgets.data.map((budget) => (
            <BudgetRow
              key={budget.id}
              budget={budget}
              year={period.year}
              month={period.month}
              onEdit={() => setEditing(budget)}
              onDelete={() => setDeleting(budget)}
            />
          ))}
        </div>
      )}
      {adding && (
        <BudgetDialog
          open
          categories={availableCategories}
          year={period.year}
          month={period.month}
          onClose={() => setAdding(false)}
        />
      )}
      {editing && (
        <BudgetDialog
          key={editing.id}
          open
          budget={editing}
          categories={expenseCategories}
          year={period.year}
          month={period.month}
          onClose={() => setEditing(null)}
        />
      )}
      <ConfirmDialog
        open={deleting !== null}
        onClose={() => setDeleting(null)}
        title={t('budgets.deleteTitle')}
        confirmLabel={t('common.delete')}
        cancelLabel={t('common.cancel')}
        busy={remove.isPending}
        onConfirm={() => deleting && remove.mutate(deleting)}
      >
        {t('budgets.deleteBody')}
      </ConfirmDialog>
    </>
  );
}
