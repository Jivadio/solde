// SPDX-License-Identifier: AGPL-3.0-or-later
// One account: its current balance, its transactions, and dialogs to add
// a transaction, to read the account's details and (owners) to edit it.
import {
  keepPreviousData,
  useMutation,
  useQuery,
  useQueryClient,
} from '@tanstack/react-query';
import { useNavigate } from '@tanstack/react-router';
import { useState } from 'react';
import { useTranslation } from 'react-i18next';
import {
  ApiError,
  api,
  call,
  type Account,
  type Transaction,
  type RuleMatch,
} from '../api/client';
import { errorMessage } from '../api/errors';
import {
  MAX_TRANSACTIONS_PAGE,
  TRANSACTIONS_PAGE,
  accountQuery,
  accountsQuery,
  accessQuery,
  allCategoriesQuery,
  allTransactionsKey,
  budgetsKey,
  categoriesQuery,
  meQuery,
  rulesQuery,
  transactionsKey,
  transactionsQuery,
} from '../api/queries';
import { Button } from '../components/Button';
import { CategoryChip } from '../components/Category';
import { Dialog, DialogFooter } from '../components/Dialog';
import { Amount, Badge, Card, Notice } from '../components/Display';
import { AmountField, SegmentedControl, SelectField, TextField } from '../components/Fields';
import { Menu } from '../components/Menu';
import { EmptyState } from '../components/States';
import { useToast } from '../components/Toast';
import { useCategoryLabel } from '../lib/categories';
import { currencySymbol } from '../lib/currencies';
import { formatDay, todayIso } from '../lib/dates';
import { useFormatLocale } from '../lib/locale';
import { formatAmount, parseAmount } from '../lib/money';
import { EditAccountDialog } from './EditAccountDialog';
import { TransactionsTable } from './TransactionsTable';
import {
  ErrorState,
  KIND_ICONS,
  KindLabel,
  LoadingState,
  PageHeader,
  PermissionBadge,
  amountError,
  groupIban,
  useForm,
} from './common';

export function AccountNotFound() {
  const { t } = useTranslation();
  return (
    <>
      <PageHeader
        title={t('account.notFoundTitle')}
        back={{ to: '/accounts', label: t('nav.accounts') }}
      />
      <Notice tone="info">{t('account.notFoundBody')}</Notice>
    </>
  );
}

/**
 * Money in and out this month, from the loaded page. `null` when the page
 * may not reach the start of the month, or when a total is not exact.
 */
function monthTotals(
  transactions: Transaction[],
  full: boolean,
): { in: number; out: number } | null {
  const month = todayIso().slice(0, 7);
  const oldest = transactions.at(-1);
  if (full && (!oldest || oldest.booking_date.slice(0, 7) >= month)) {
    return null;
  }
  let moneyIn = 0n;
  let moneyOut = 0n;
  for (const tx of transactions) {
    if (tx.status !== 'booked' || tx.booking_date.slice(0, 7) !== month) {
      continue;
    }
    if (tx.amount_minor > 0) moneyIn += BigInt(tx.amount_minor);
    else moneyOut += BigInt(tx.amount_minor);
  }
  const limit = BigInt(Number.MAX_SAFE_INTEGER);
  if (moneyIn > limit || -moneyOut > limit) return null;
  return { in: Number(moneyIn), out: Number(moneyOut) };
}

function BalanceStrip({
  account,
  month,
  onSetBalance,
}: {
  account: Account;
  month: { in: number; out: number } | null;
  /** Owners only: opens the dialog that sets the opening balance. */
  onSetBalance?: () => void;
}) {
  const { t } = useTranslation();
  const locale = useFormatLocale();
  const money = {
    currency: account.currency,
    digits: account.minor_digits,
  };

  if (account.current_balance_minor == null) {
    return (
      <Card className="sd-balance-unknown">
        <h2 className="heading">{t('account.balanceUnknownTitle')}</h2>
        <p className="body sd-muted">{t('account.balanceUnknownBody')}</p>
        {onSetBalance ? (
          <div className="sd-balance-unknown__action">
            <Button variant="secondary" onClick={onSetBalance}>
              {t('account.setBalance')}
            </Button>
          </div>
        ) : (
          <p className="caption sd-muted">
            {t('account.balanceUnknownAskOwner')}
          </p>
        )}
      </Card>
    );
  }

  return (
    <section
      className="sd-card sd-card--inverse sd-balance"
      aria-labelledby="balance-title"
    >
      <div className="sd-balance__main">
        <h2 id="balance-title" className="overline sd-muted">
          {t('account.currentBalance')}
        </h2>
        <Amount
          value={account.current_balance_minor}
          size="xl"
          alertNegative
          {...money}
        />
        {account.balance_minor != null && (
          <p className="caption sd-muted">
            {t('account.openingBalance', {
              amount: formatAmount(account.balance_minor, {
                locale,
                ...money,
              }),
            })}
          </p>
        )}
      </div>
      {month && (
        <dl className="sd-balance__month">
          <div>
            <dt className="caption sd-muted">{t('account.monthIn')}</dt>
            <dd>
              <Amount value={month.in} signed {...money} />
            </dd>
          </div>
          <div>
            <dt className="caption sd-muted">{t('account.monthOut')}</dt>
            <dd>
              <Amount value={month.out} {...money} />
            </dd>
          </div>
        </dl>
      )}
    </section>
  );
}

type Direction = 'out' | 'in';

interface TransactionValues extends Record<string, string> {
  amount: string;
  label: string;
  booking_date: string;
  category: string;
}

function AddTransactionDialog({
  account,
  open,
  onClose,
  onAdded,
}: {
  account: Account;
  open: boolean;
  onClose: () => void;
  onAdded: (transaction: Transaction) => void;
}) {
  const { t } = useTranslation();
  const locale = useFormatLocale();
  const queryClient = useQueryClient();
  const toast = useToast();

  const create = useMutation({
    mutationFn: ({
      values,
      direction,
    }: {
      values: TransactionValues;
      direction: Direction;
    }) => {
      const parsed = parseAmount(values.amount, {
        locale,
        digits: account.minor_digits,
      });
      const magnitude = parsed.ok ? Math.abs(parsed.minor) : 0;
      return call(
        api.POST('/api/v1/accounts/{account_id}/transactions', {
          params: { path: { account_id: account.id } },
          body: {
            booking_date: values.booking_date,
            amount_minor: direction === 'out' ? -magnitude : magnitude,
            currency: account.currency,
            label: values.label.trim(),
            ...(values.category ? { category_id: values.category } : {}),
          },
        }),
      );
    },
    onSuccess: async (transaction) => {
      onClose();
      toast(t('transactions.added'));
      onAdded(transaction);
      // The balance moves with every booked transaction.
      await Promise.all([
        queryClient.invalidateQueries({
          queryKey: transactionsKey(account.id),
        }),
        queryClient.invalidateQueries({
          queryKey: accountQuery(account.id).queryKey,
          exact: true,
        }),
        queryClient.invalidateQueries({
          queryKey: accountsQuery.queryKey,
          exact: true,
        }),
        // A categorized booked debit feeds the member's budgets.
        queryClient.invalidateQueries({ queryKey: budgetsKey }),
      ]);
    },
  });

  return (
    <Dialog
      open={open}
      onClose={() => {
        create.reset();
        onClose();
      }}
      busy={create.isPending}
      title={t('transactions.addTitle')}
      description={t('transactions.addSubtitle', { account: account.name })}
    >
      <TransactionForm
        account={account}
        pending={create.isPending}
        error={create.isError ? create.error : null}
        onCancel={onClose}
        onSubmit={(values, direction) => create.mutate({ values, direction })}
      />
    </Dialog>
  );
}

function TransactionForm({
  account,
  pending,
  error,
  onCancel,
  onSubmit,
}: {
  account: Account;
  pending: boolean;
  error: unknown;
  onCancel: () => void;
  onSubmit: (values: TransactionValues, direction: Direction) => void;
}) {
  const { t } = useTranslation();
  const locale = useFormatLocale();
  const [direction, setDirection] = useState<Direction>('out');
  const digits = account.minor_digits;
  const categories = useQuery(categoriesQuery);
  const categoryLabel = useCategoryLabel();

  const form = useForm<TransactionValues>(
    { amount: '', label: '', booking_date: todayIso(), category: '' },
    (v) => {
      const errors: Partial<TransactionValues> = {};
      const parsed = parseAmount(v.amount, { locale, digits });
      if (!parsed.ok) {
        errors.amount = amountError(t, parsed.error, digits);
      } else if (parsed.minor === 0) {
        errors.amount = t('transactions.errors.amountZero');
      }
      if (!v.label.trim())
        errors.label = t('transactions.errors.labelRequired');
      if (!/^\d{4}-\d{2}-\d{2}$/.test(v.booking_date))
        errors.booking_date = t('transactions.errors.dateRequired');
      return errors;
    },
  );

  return (
    <form
      className="sd-dialog__body sd-form"
      onSubmit={form.handleSubmit((v) => onSubmit(v, direction))}
      noValidate
    >
      {error != null && (
        <Notice tone="negative" title={t('transactions.addFailed')}>
          {errorMessage(t, error)}
        </Notice>
      )}
      <SegmentedControl<Direction>
        label={t('transactions.direction')}
        value={direction}
        onChange={setDirection}
        options={[
          { value: 'out', label: t('transactions.moneyOut') },
          { value: 'in', label: t('transactions.moneyIn') },
        ]}
      />
      <AmountField
        label={t('transactions.amount')}
        currencyLabel={currencySymbol(locale, account.currency)}
        {...form.bind('amount')}
      />
      <TextField
        label={t('transactions.label')}
        hint={t('transactions.labelHint')}
        autoComplete="off"
        {...form.bind('label')}
      />
      <TextField
        label={t('transactions.date')}
        type="date"
        {...form.bind('booking_date')}
      />
      <SelectField
        label={t('transactions.category')}
        hint={t('transactions.categoryHint')}
        {...form.bind('category')}
      >
        <option value="">{t('categories.none')}</option>
        {(categories.data ?? []).map((category) => (
          <option key={category.id} value={category.id}>
            {categoryLabel(category)}
          </option>
        ))}
      </SelectField>
      <DialogFooter>
        <Button variant="ghost" onClick={onCancel} disabled={pending}>
          {t('common.cancel')}
        </Button>
        <Button type="submit" icon="plus" loading={pending}>
          {t('transactions.submit')}
        </Button>
      </DialogFooter>
    </form>
  );
}

function AccountDetailsDialog({
  account,
  open,
  onClose,
}: {
  account: Account;
  open: boolean;
  onClose: () => void;
}) {
  const { t } = useTranslation();
  const locale = useFormatLocale();
  const currencyName =
    new Intl.DisplayNames([locale], { type: 'currency' }).of(
      account.currency,
    ) ?? account.currency;
  return (
    <Dialog open={open} onClose={onClose} title={t('account.details')}>
      <div className="sd-dialog__body">
        <dl className="sd-details">
          <div>
            <dt className="caption sd-muted">{t('account.name')}</dt>
            <dd className="body">{account.name}</dd>
          </div>
          <div>
            <dt className="caption sd-muted">{t('newAccount.kind')}</dt>
            <dd className="body">
              <KindLabel kind={account.kind} />
            </dd>
          </div>
          <div>
            <dt className="caption sd-muted">{t('newAccount.currency')}</dt>
            <dd className="body">{`${account.currency} · ${currencyName}`}</dd>
          </div>
          <div>
            <dt className="caption sd-muted">{t('newAccount.iban')}</dt>
            <dd className="body sd-iban">
              {account.iban ? groupIban(account.iban) : t('account.noIban')}
            </dd>
          </div>
          <div>
            <dt className="caption sd-muted">
              {t('account.openingBalanceLabel')}
            </dt>
            <dd className="body">
              {account.balance_minor == null ? (
                t('account.notRecorded')
              ) : (
                <Amount
                  value={account.balance_minor}
                  currency={account.currency}
                  digits={account.minor_digits}
                />
              )}
            </dd>
          </div>
          <div>
            <dt className="caption sd-muted">{t('account.yourAccess')}</dt>
            <dd className="body">{t(`permissions.${account.permission}`)}</dd>
          </div>
        </dl>
        <DialogFooter>
          <Button variant="secondary" onClick={onClose}>
            {t('common.close')}
          </Button>
        </DialogFooter>
      </div>
    </Dialog>
  );
}

function TransactionsCard({
  account,
  transactions,
  limit,
  onLoadMore,
  canWrite,
  onAdd,
  highlightId,
  onSelect,
}: {
  account: Account;
  transactions: ReturnType<typeof useAccountTransactions>;
  limit: number;
  onLoadMore: () => void;
  canWrite: boolean;
  onAdd: () => void;
  highlightId: string | null;
  onSelect: (transaction: Transaction) => void;
}) {
  const { t } = useTranslation();
  // A full page means there may be older ones.
  const full = transactions.data?.length === limit;
  return (
    <Card flush title={t('transactions.title')} titleId="transactions-title">
      {transactions.isPending ? (
        <div className="sd-card__pad">
          <LoadingState />
        </div>
      ) : transactions.isError ? (
        <div className="sd-card__pad">
          <ErrorState
            error={transactions.error}
            onRetry={() => void transactions.refetch()}
          />
        </div>
      ) : transactions.data.length === 0 ? (
        <EmptyState
          level={3}
          icon="clock"
          title={t('transactions.emptyTitle')}
          action={
            canWrite && (
              <Button variant="secondary" icon="plus" onClick={onAdd}>
                {t('transactions.addTitle')}
              </Button>
            )
          }
        >
          {canWrite
            ? t('transactions.emptyBody')
            : t('transactions.emptyBodyReadOnly')}
        </EmptyState>
      ) : (
        <>
          <TransactionsTable
            transactions={transactions.data}
            caption={t('transactions.caption', { account: account.name })}
            highlightId={highlightId}
            onSelect={onSelect}
          />
          {full && (
            <div className="sd-list-footer">
              <p className="caption sd-muted">
                {t('transactions.showingLatest', { count: limit })}
              </p>
              {limit < MAX_TRANSACTIONS_PAGE && (
                <Button
                  variant="secondary"
                  loading={transactions.isFetching}
                  onClick={onLoadMore}
                >
                  {t('transactions.loadMore')}
                </Button>
              )}
            </div>
          )}
        </>
      )}
    </Card>
  );
}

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
  const canSubmit =
    selected.length > 0 && category !== '' && validPriority;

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

/**
 * One transaction in full: what it was, when, how much, and its category.
 * Anyone who can see the account may open it; changing the category needs
 * Write or Owner.
 */
function TransactionDialog({
  account,
  transaction,
  canWrite,
  shared,
  onClose,
}: {
  account: Account;
  transaction: Transaction;
  canWrite: boolean;
  shared: boolean;
  onClose: () => void;
}) {
  const { t } = useTranslation();
  const locale = useFormatLocale();
  const queryClient = useQueryClient();
  const toast = useToast();
  const categories = useQuery(categoriesQuery);
  const me = useQuery(meQuery);
  const categoryLabel = useCategoryLabel();
  const [category, setCategory] = useState(transaction.category?.id ?? '');
  const [creatingRule, setCreatingRule] = useState(false);
  const personalCategory =
    transaction.category?.scope === 'personal' ? transaction.category : null;
  const canPromote =
    me.data?.user.role === 'admin' && personalCategory !== null;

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
                shared={shared}
                onClose={() => setCreatingRule(false)}
              />
            )}
          </>
        ) : (
          <>
            <p className="caption sd-muted">{t('transactions.readOnlyCategory')}</p>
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

function useAccountTransactions(accountId: string, limit: number) {
  return useQuery({
    ...transactionsQuery(accountId, limit),
    // Keep the rows on screen while a larger page loads.
    placeholderData: keepPreviousData,
  });
}

function AccountView({ account }: { account: Account }) {
  const { t } = useTranslation();
  const navigate = useNavigate();
  const [limit, setLimit] = useState(TRANSACTIONS_PAGE);
  const [dialog, setDialog] = useState<
    'add' | 'details' | 'edit' | 'balance' | null
  >(null);
  const [highlightId, setHighlightId] = useState<string | null>(null);
  const [selected, setSelected] = useState<Transaction | null>(null);
  const transactions = useAccountTransactions(account.id, limit);
  const isOwner = account.permission === 'owner';
  // The access list is owner-only; another member only ever sees an account
  // somebody shared with them, so it is shared by definition.
  const access = useQuery({
    ...accessQuery(account.id),
    enabled: isOwner,
  });
  const shared = !isOwner || (access.data?.length ?? 0) > 1;

  const canWrite = isOwner || account.permission === 'write';
  // While a larger page loads, the previous one is shown: not a full month.
  const month =
    transactions.data && !transactions.isPlaceholderData
      ? monthTotals(transactions.data, transactions.data.length === limit)
      : null;
  // An empty list has its own add action (DESIGN.md: one primary action).
  const emptyList = transactions.data?.length === 0;

  return (
    <>
      <PageHeader
        title={account.name}
        back={{ to: '/accounts', label: t('nav.accounts') }}
        subtitle={
          <span className="sd-row">
            <Badge icon={KIND_ICONS[account.kind]}>
              <KindLabel kind={account.kind} />
            </Badge>
            <PermissionBadge permission={account.permission} />
            {!canWrite && (
              <span className="caption">{t('account.readOnlyBody')}</span>
            )}
          </span>
        }
        actions={
          <>
            {canWrite && !emptyList && (
              <Button icon="plus" onClick={() => setDialog('add')}>
                {t('transactions.addTitle')}
              </Button>
            )}
            <Menu
              label={t('account.moreActions', { account: account.name })}
              items={[
                ...(isOwner
                  ? [
                      {
                        label: t('account.edit'),
                        icon: 'pencil' as const,
                        onSelect: () => setDialog('edit'),
                      },
                      {
                        label: t('account.manageSharing'),
                        icon: 'users' as const,
                        onSelect: () =>
                          void navigate({
                            to: '/accounts/$accountId/sharing',
                            params: { accountId: account.id },
                          }),
                      },
                    ]
                  : []),
                {
                  label: t('account.details'),
                  icon: 'info',
                  onSelect: () => setDialog('details'),
                },
              ]}
            />
          </>
        }
      />
      <BalanceStrip
        account={account}
        month={month}
        onSetBalance={isOwner ? () => setDialog('balance') : undefined}
      />
      <TransactionsCard
        account={account}
        transactions={transactions}
        limit={limit}
        onLoadMore={() =>
          setLimit((current) =>
            Math.min(current + TRANSACTIONS_PAGE, MAX_TRANSACTIONS_PAGE),
          )
        }
        canWrite={canWrite}
        onAdd={() => setDialog('add')}
        highlightId={highlightId}
        onSelect={setSelected}
      />
      {selected && (
        <TransactionDialog
          key={selected.id}
          account={account}
          transaction={selected}
          canWrite={canWrite}
          shared={shared}
          onClose={() => setSelected(null)}
        />
      )}
      {canWrite && (
        <AddTransactionDialog
          account={account}
          open={dialog === 'add'}
          onClose={() => setDialog(null)}
          onAdded={(transaction) => setHighlightId(transaction.id)}
        />
      )}
      <AccountDetailsDialog
        account={account}
        open={dialog === 'details'}
        onClose={() => setDialog(null)}
      />
      {isOwner && (
        <EditAccountDialog
          account={account}
          mode={dialog === 'balance' ? 'balance' : 'edit'}
          open={dialog === 'edit' || dialog === 'balance'}
          onClose={() => setDialog(null)}
        />
      )}
    </>
  );
}

export function AccountScreen({ accountId }: { accountId: string }) {
  const account = useQuery(accountQuery(accountId));

  if (account.isPending) return <LoadingState variant="page" />;
  if (account.isError) {
    if (account.error instanceof ApiError && account.error.status === 404) {
      return <AccountNotFound />;
    }
    return (
      <ErrorState
        error={account.error}
        onRetry={() => void account.refetch()}
      />
    );
  }
  return <AccountView account={account.data} />;
}
