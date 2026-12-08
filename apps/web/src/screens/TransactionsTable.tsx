// SPDX-License-Identifier: AGPL-3.0-or-later
// Transactions as a table grouped by day (DESIGN.md, DataTable). No icon
// tile per row until transactions have categories: the sign and the
// `positive` colour say which way the money went. An internal transfer
// carries a badge; when its other side is on an account the member cannot
// see, the API sends no detail about it and the badge says so.
import { useTranslation } from 'react-i18next';
import type { Transaction, TransactionCategory } from '../api/client';
import { CategoryChip } from '../components/Category';
import { Amount, Badge } from '../components/Display';
import { Select } from '../components/Fields';
import { useCategoryLabel } from '../lib/categories';
import { formatDay } from '../lib/dates';
import { useFormatLocale } from '../lib/locale';

/** Inline recategorization, for lists where rows can be edited in place. */
interface CategoryEditor {
  /** Categories the member may pick, translated by the table. */
  options: TransactionCategory[];
  /** `null` clears the category. */
  onSelect: (transaction: Transaction, categoryId: string | null) => void;
  /** Rows the member may edit (write or owner permission on the account). */
  canEdit: (transaction: Transaction) => boolean;
  /** The transaction whose change is in flight, if any. */
  pendingId?: string | null;
}

interface TransactionsTableProps {
  transactions: Transaction[];
  /** Read by screen readers as the table's name. */
  caption: string;
  /** Account names by id: shown under each label (the overview). */
  accountNames?: ReadonlyMap<string, string>;
  /** A row just added, flashed once. */
  highlightId?: string | null;
  /**
   * Group rows under day headings (an account's history). Off for a short
   * list (the overview), where the day goes under the label instead.
   */
  grouped?: boolean;
  /** Open a row's details. Rows are not clickable without it. */
  onSelect?: (transaction: Transaction) => void;
  /** Offers a category picker in each editable row. */
  categoryEditor?: CategoryEditor;
}

/**
 * A category picker for one row. An archived category still on the
 * transaction is offered too, so opening the picker never drops it.
 */
function RowCategoryPicker({
  transaction,
  editor,
}: {
  transaction: Transaction;
  editor: CategoryEditor;
}) {
  const { t } = useTranslation();
  const label = useCategoryLabel();
  const current = transaction.category;
  const options = editor.options.some(
    (option) => option.id === current?.id,
  )
    ? editor.options
    : current
      ? [...editor.options, current]
      : editor.options;
  return (
    <span
      className="sd-table__control"
      onClick={(event) => event.stopPropagation()}
    >
      <Select
        aria-label={t('transactions.categoryFor', { label: transaction.label })}
        value={current?.id ?? ''}
        disabled={editor.pendingId === transaction.id}
        onChange={(event) =>
          editor.onSelect(transaction, event.target.value || null)
        }
      >
        <option value="">{t('categories.none')}</option>
        {options.map((option) => (
          <option key={option.id} value={option.id}>
            {label(option)}
          </option>
        ))}
      </Select>
    </span>
  );
}

/** Consecutive transactions on the same booking day. */
function byDay(transactions: Transaction[]) {
  const groups: Array<{ day: string; rows: Transaction[] }> = [];
  for (const transaction of transactions) {
    const last = groups.at(-1);
    if (last && last.day === transaction.booking_date) {
      last.rows.push(transaction);
    } else {
      groups.push({ day: transaction.booking_date, rows: [transaction] });
    }
  }
  return groups;
}

/** The badge of a transaction that is one side of an internal transfer. */
function TransferBadge({
  transfer,
  accountNames,
}: {
  transfer: NonNullable<Transaction['transfer']>;
  accountNames: ReadonlyMap<string, string> | undefined;
}) {
  const { t } = useTranslation();
  const counterpart = transfer.counterpart;
  const name = counterpart ? accountNames?.get(counterpart.account_id) : undefined;
  const text = !counterpart
    ? t('transactions.transferHidden')
    : name
      ? t('transactions.transferWith', { account: name })
      : t('transactions.transfer');
  return (
    <span title={t('transactions.transferHint')}>
      <Badge icon="link">{text}</Badge>
    </span>
  );
}

/** The label, day/account line and category of one row. */
function TransactionText({
  transaction,
  account,
  grouped,
  showCategory = true,
}: {
  transaction: Transaction;
  account: string | undefined;
  grouped: boolean;
  showCategory?: boolean;
}) {
  const { t } = useTranslation();
  const locale = useFormatLocale();
  return (
    <>
      {/* User or bank text: shown as-is, never translated. */}
      <span className="body sd-table__label">{transaction.label}</span>
      {!grouped && (
        <span className="caption sd-muted">
          {account
            ? t('transactions.accountOnDay', {
                account,
                date: formatDay(transaction.booking_date, locale),
              })
            : formatDay(transaction.booking_date, locale)}
        </span>
      )}
      {showCategory && transaction.category && (
        <CategoryChip category={transaction.category} withArchived />
      )}
    </>
  );
}

export function TransactionsTable({
  transactions,
  caption,
  accountNames,
  highlightId,
  grouped = true,
  onSelect,
  categoryEditor,
}: TransactionsTableProps) {
  const { t } = useTranslation();
  const locale = useFormatLocale();
  return (
    <table className="sd-table sd-table--transactions">
      <caption className="sd-visually-hidden">{caption}</caption>
      <thead>
        <tr>
          <th scope="col" className="caption">
            {t('transactions.columns.description')}
          </th>
          <th scope="col" className="caption">
            {t('transactions.columns.status')}
          </th>
          <th scope="col" className="caption sd-table__num">
            {t('transactions.columns.amount')}
          </th>
        </tr>
      </thead>
      {(grouped ? byDay(transactions) : [{ day: '', rows: transactions }]).map(
        ({ day, rows }) => (
          <tbody key={day}>
            {grouped && (
              <tr className="sd-table__day">
                <th scope="rowgroup" colSpan={3} className="overline">
                  {formatDay(day, locale)}
                </th>
              </tr>
            )}
            {rows.map((transaction) => {
              const pending = transaction.status === 'pending';
              const account = accountNames?.get(transaction.account_id);
              return (
                <tr
                  key={transaction.id}
                  className={[
                    'sd-table__row',
                    onSelect ? 'sd-table__row--clickable' : '',
                    pending ? 'sd-table__row--pending' : '',
                    transaction.id === highlightId ? 'sd-table__row--new' : '',
                  ]
                    .filter(Boolean)
                    .join(' ')}
                  onClick={onSelect ? () => onSelect(transaction) : undefined}
                >
                  <td className="sd-table__main">
                    {onSelect ? (
                      <button
                        type="button"
                        className="sd-table__open"
                        onClick={(event) => {
                          event.stopPropagation();
                          onSelect(transaction);
                        }}
                      >
                        <TransactionText
                          transaction={transaction}
                          account={account}
                          grouped={grouped}
                          showCategory={!categoryEditor}
                        />
                      </button>
                    ) : (
                      <TransactionText
                        transaction={transaction}
                        account={account}
                        grouped={grouped}
                        showCategory={!categoryEditor}
                      />
                    )}
                    {categoryEditor && categoryEditor.canEdit(transaction) && (
                      <RowCategoryPicker
                        transaction={transaction}
                        editor={categoryEditor}
                      />
                    )}
                    {categoryEditor &&
                      !categoryEditor.canEdit(transaction) &&
                      transaction.category && (
                        <CategoryChip
                          category={transaction.category}
                          withArchived
                        />
                      )}
                  </td>
                  <td className="sd-table__status">
                    {pending && (
                      <Badge tone="warning" icon="clock">
                        {t('transactions.pending')}
                      </Badge>
                    )}
                    {transaction.transfer && (
                      <TransferBadge
                        transfer={transaction.transfer}
                        accountNames={accountNames}
                      />
                    )}
                  </td>
                  <td className="sd-table__num">
                    <Amount
                      value={transaction.amount_minor}
                      currency={transaction.currency}
                      digits={transaction.minor_digits}
                      signed
                    />
                  </td>
                </tr>
              );
            })}
          </tbody>
        ),
      )}
    </table>
  );
}
