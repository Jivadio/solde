// SPDX-License-Identifier: AGPL-3.0-or-later
// One transaction in full, shared by the account screen and the
// all-transactions list: what it was, when, how much, and its category.
// Anyone who can see the account may open it; changing the category needs
// Write or Owner, and a rule can be created from its real label.
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { useState } from 'react';
import { useTranslation } from 'react-i18next';
import {
  api,
  call,
  type Account,
  type RuleMatch,
  type Transaction,
} from '../api/client';
import { errorMessage } from '../api/errors';
import {
  accessQuery,
  allCategoriesQuery,
  allTransactionsKey,
  budgetsKey,
  categoriesQuery,
  meQuery,
  rulesQuery,
  transactionsKey,
} from '../api/queries';
import { Button } from '../components/Button';
import { CategoryChip } from '../components/Category';
import { Dialog, DialogFooter } from '../components/Dialog';
import { Amount, Notice } from '../components/Display';
import { SegmentedControl, SelectField, TextField } from '../components/Fields';
import { useToast } from '../components/Toast';
import { useCategoryLabel } from '../lib/categories';
import { formatDay } from '../lib/dates';
import { useFormatLocale } from '../lib/locale';

/**
 * The distinct words of a bank label, for the rule picker. Splitting on
 * anything non-alphanumeric mirrors the server's normalization; the server
 * checks each choice against the real label again.
 */
function labelWords(label: string): string[] {
  const seen = new Set<string>();
  const words: string[] = [];
  for (const word of label.split(/[^\p{L}\p{N}]+/u)) {
    if (!word) continue;
    const key = word.toLocaleLowerCase();
    if (seen.has(key)) continue;
    seen.add(key);
    words.push(word);
  }
  return words;
}

/**
 * Whether an account has more than its owner on it, or `undefined` while an
 * owner's access list loads. The access list is owner-only; another member
 * only ever sees an account somebody shared with them, so it is shared by
 * definition. Until the list arrives, callers treat the account as shared:
 * the narrower choice (only household categories).
 */
function useSharedAccount(account: Account): boolean | undefined {
  const isOwner = account.permission === 'owner';
  const access = useQuery({
    ...accessQuery(account.id),
    enabled: isOwner,
  });
  if (!isOwner) return true;
  return access.data ? access.data.length > 1 : undefined;
}

/**
 * Creates a rule from this transaction. The member picks words from the real
 * label, an AND/OR mode and the target category; applying it to past
 * transactions stays a separate, confirmed action.
 */
function CreateRuleDialog({
  transaction,
  shared,
  onClose,
}: {
  transaction: Transaction;
  shared: boolean;
  onClose: () => void;
}) {
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const toast = useToast();
  const categories = useQuery(categoriesQuery);
  const words = labelWords(transaction.label);
  const [selected, setSelected] = useState<string[]>([]);
  const [category, setCategory] = useState('');
  const [mode, setMode] = useState<RuleMatch>('any');
  const [priority, setPriority] = useState('10');

  const options = (categories.data ?? []).filter(
    (option) => !shared || option.scope === 'household',
  );
  const priorityValue = Number(priority);
  const validPriority =
    Number.isInteger(priorityValue) &&
    priorityValue >= 0 &&
    priorityValue <= 1000;
  const canSubmit = selected.length > 0 && category !== '' && validPriority;

  const create = useMutation({
    mutationFn: () =>
      call(
        api.POST('/api/v1/rules', {
          body: {
            transaction_id: transaction.id,
            category_id: category,
            terms: selected,
            match_mode: mode,
            priority: priorityValue,
          },
        }),
      ),
    onSuccess: async () => {
      toast(t('rules.created'));
      onClose();
      await queryClient.invalidateQueries({ queryKey: rulesQuery.queryKey });
    },
  });

  const toggle = (word: string) =>
    setSelected((current) =>
      current.includes(word)
        ? current.filter((choice) => choice !== word)
        : [...current, word],
    );

  return (
    <Dialog
      open
      onClose={() => {
        create.reset();
        onClose();
      }}
      busy={create.isPending}
      title={t('rules.createTitle')}
      description={transaction.label}
    >
      <div className="sd-dialog__body sd-form">
        {create.isError && (
          <Notice tone="negative" title={t('rules.createFailed')}>
            {errorMessage(t, create.error)}
          </Notice>
        )}
        <p className="caption sd-muted">{t('rules.wordsHint')}</p>
        <div className="sd-stack">
          {words.map((word) => (
            <label key={word} className="label sd-inline-check">
              <input
                type="checkbox"
                checked={selected.includes(word)}
                onChange={() => toggle(word)}
              />
              <span>{word}</span>
            </label>
          ))}
        </div>
        <SegmentedControl
          label={t('rules.match')}
          showLabel
          value={mode}
          onChange={setMode}
          options={[
            { value: 'all', label: t('rules.matchAll') },
            { value: 'any', label: t('rules.matchAny') },
          ]}
        />
        <SelectField
          label={t('rules.category')}
          hint={shared ? t('rules.sharedCategoryHint') : undefined}
          value={category}
          onChange={(event) => setCategory(event.target.value)}
        >
          <option value="">{t('rules.chooseCategory')}</option>
          {options.map((option) => (
            <option key={option.id} value={option.id}>
              {option.name}
            </option>
          ))}
        </SelectField>
        <TextField
          label={t('rules.priority')}
          hint={t('rules.priorityHint')}
          type="number"
          min={0}
          max={1000}
          value={priority}
          onChange={(event) => setPriority(event.target.value)}
        />
        <DialogFooter>
          <Button variant="ghost" onClick={onClose} disabled={create.isPending}>
            {t('common.cancel')}
          </Button>
          <Button
            type="button"
            icon="plus"
            loading={create.isPending}
            disabled={!canSubmit}
            onClick={() => create.mutate()}
          >
            {t('rules.create')}
          </Button>
        </DialogFooter>
      </div>
    </Dialog>
  );
}

export function TransactionDialog({
  account,
  transaction,
  canWrite,
  onClose,
}: {
  account: Account;
  transaction: Transaction;
  /** Write or Owner on the account: changes the category, creates rules. */
  canWrite: boolean;
  onClose: () => void;
}) {
  const { t } = useTranslation();
  const locale = useFormatLocale();
  const queryClient = useQueryClient();
  const toast = useToast();
  const categories = useQuery(categoriesQuery);
  const me = useQuery(meQuery);
  const categoryLabel = useCategoryLabel();
  const shared = useSharedAccount(account);
  const [category, setCategory] = useState(transaction.category?.id ?? '');
  const [creatingRule, setCreatingRule] = useState(false);
  const personalCategory =
    transaction.category?.scope === 'personal' ? transaction.category : null;
  const canPromote = me.data?.user.role === 'admin' && personalCategory !== null;

  const save = useMutation({
    mutationFn: () =>
      call(
        api.PATCH('/api/v1/transactions/{transaction_id}', {
          params: { path: { transaction_id: transaction.id } },
          body: { category_id: category === '' ? null : category },
        }),
      ),
    onSuccess: async () => {
      toast(t('transactions.categorySaved'));
      onClose();
      await Promise.all([
        queryClient.invalidateQueries({
          queryKey: transactionsKey(account.id),
        }),
        queryClient.invalidateQueries({ queryKey: allTransactionsKey }),
        queryClient.invalidateQueries({ queryKey: budgetsKey }),
      ]);
    },
  });

  const promote = useMutation({
    mutationFn: () => {
      if (!personalCategory) throw new Error('no personal category');
      return call(
        api.POST('/api/v1/categories/{category_id}/promote', {
          params: { path: { category_id: personalCategory.id } },
          body: { transaction_id: transaction.id },
        }),
      );
    },
    onSuccess: async () => {
      toast(t('categories.promoted'));
      onClose();
      await Promise.all([
        queryClient.invalidateQueries({ queryKey: categoriesQuery.queryKey }),
        queryClient.invalidateQueries({
          queryKey: allCategoriesQuery.queryKey,
        }),
        queryClient.invalidateQueries({
          queryKey: transactionsKey(account.id),
        }),
        queryClient.invalidateQueries({ queryKey: allTransactionsKey }),
      ]);
    },
  });

  return (
    <Dialog
      open
      onClose={onClose}
      busy={save.isPending || promote.isPending}
      title={t('transactions.detailsTitle')}
      description={transaction.label}
    >
      <div className="sd-dialog__body sd-form">
        {save.isError && (
          <Notice tone="negative" title={t('transactions.categoryFailed')}>
            {errorMessage(t, save.error)}
          </Notice>
        )}
        <dl className="sd-details">
          <div>
            <dt className="caption sd-muted">{t('transactions.amount')}</dt>
            <dd>
              <Amount
                value={transaction.amount_minor}
                currency={transaction.currency}
                digits={transaction.minor_digits}
                signed
              />
            </dd>
          </div>
          <div>
            <dt className="caption sd-muted">{t('transactions.date')}</dt>
            <dd>{formatDay(transaction.booking_date, locale)}</dd>
          </div>
          <div>
            <dt className="caption sd-muted">
              {t('transactions.columns.status')}
            </dt>
            <dd>
              {transaction.status === 'pending'
                ? t('transactions.pending')
                : t('transactions.booked')}
            </dd>
          </div>
          <div>
            <dt className="caption sd-muted">{t('transactions.account')}</dt>
            <dd>{account.name}</dd>
          </div>
        </dl>
        {canPromote && (
          <div className="sd-stack">
            {promote.isError && (
              <Notice tone="negative" title={t('categories.promoteFailed')}>
                {errorMessage(t, promote.error)}
              </Notice>
            )}
            <Button
              variant="secondary"
              icon="users"
              loading={promote.isPending}
              onClick={() => promote.mutate()}
            >
              {t('categories.promote')}
            </Button>
          </div>
        )}
        {canWrite ? (
          <>
            <SelectField
              label={t('transactions.category')}
              hint={t('transactions.categoryHint')}
              value={category}
              onChange={(event) => setCategory(event.target.value)}
            >
              <option value="">{t('categories.none')}</option>
              {(categories.data ?? []).map((option) => (
                <option key={option.id} value={option.id}>
                  {categoryLabel(option)}
                </option>
              ))}
            </SelectField>
            <DialogFooter>
              <Button variant="ghost" onClick={onClose} disabled={save.isPending}>
                {t('common.cancel')}
              </Button>
              <Button
                type="button"
                loading={save.isPending}
                onClick={() => save.mutate()}
              >
                {t('transactions.saveCategory')}
              </Button>
            </DialogFooter>
            <Button
              variant="secondary"
              icon="tag"
              disabled={labelWords(transaction.label).length === 0}
              onClick={() => setCreatingRule(true)}
            >
              {t('rules.createFromTransaction')}
            </Button>
            {creatingRule && (
              <CreateRuleDialog
                transaction={transaction}
                shared={shared ?? true}
                onClose={() => setCreatingRule(false)}
              />
            )}
          </>
        ) : (
          <>
            <p className="caption sd-muted">
              {t('transactions.readOnlyCategory')}
            </p>
            <div className="sd-field">
              <span className="sd-field__label label">
                {t('transactions.category')}
              </span>
              {transaction.category ? (
                <CategoryChip category={transaction.category} withArchived />
              ) : (
                <span className="body">{t('categories.none')}</span>
              )}
            </div>
            <DialogFooter>
              <Button variant="secondary" onClick={onClose}>
                {t('common.close')}
              </Button>
            </DialogFooter>
          </>
        )}
      </div>
    </Dialog>
  );
}
