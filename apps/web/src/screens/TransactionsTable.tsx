// SPDX-License-Identifier: AGPL-3.0-or-later
// Transactions as a table grouped by day (DESIGN.md, DataTable). No icon
// tile per row until transactions have categories: the sign and the
// `positive` colour say which way the money went. An internal transfer
// carries a badge; when its other side is on an account the member cannot
// see, the API sends no detail about it and the badge says so.
import { useTranslation } from 'react-i18next';
import type { Transaction } from '../api/client';
import { CategoryChip } from '../components/Category';
import { Amount, Badge } from '../components/Display';
import { formatDay } from '../lib/dates';
import { useFormatLocale } from '../lib/locale';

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
}: {
  transaction: Transaction;
  account: string | undefined;
  grouped: boolean;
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
      {transaction.category && (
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
                        />
                      </button>
                    ) : (
                      <TransactionText
                        transaction={transaction}
                        account={account}
                        grouped={grouped}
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
