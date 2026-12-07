// SPDX-License-Identifier: AGPL-3.0-or-later
// Progress of one category budget (DESIGN.md, BudgetGauge): how much of the
// limit is spent, what is left, and how many days remain. Amounts stay in
// integer minor units; the percentage is computed with BigInt, never floats.
import { useTranslation } from 'react-i18next';
import { useFormatLocale } from '../lib/locale';
import { formatAmount } from '../lib/money';
import { Icon, type IconName } from './Icon';
import { Badge } from './Display';

interface BudgetGaugeProps {
  label: string;
  /** Integer minor units, positive. */
  spent: number;
  currency: string;
  /** Minor-unit digits of `currency`, from the API. */
  digits: number;
  /** Integer minor units, positive. */
  limit: number;
  icon?: IconName;
  /** Percentage from which the gauge turns `warning` (default 80). */
  warnAt?: number;
  /** Days left in the month, when the month is the current one. */
  daysLeft?: number;
  /** The category is archived; the budget keeps its history. */
  archived?: boolean;
  style?: React.CSSProperties;
}

type GaugeTone = 'highlight' | 'warning' | 'negative';

export function BudgetGauge({
  label,
  spent,
  currency,
  digits,
  limit,
  icon,
  warnAt = 80,
  daysLeft,
  archived = false,
  style,
}: BudgetGaugeProps) {
  const { t } = useTranslation();
  const locale = useFormatLocale();
  const ratio =
    limit > 0 ? Number((BigInt(spent) * 100n) / BigInt(limit)) : 100;
  const tone: GaugeTone =
    spent > limit ? 'negative' : ratio >= warnAt ? 'warning' : 'highlight';
  const filled = Math.max(0, Math.min(100, ratio));
  const remaining = limit - spent;
  const overspent = spent > limit;
  const status =
    overspent
      ? t('budgets.over', {
          amount: formatAmount(spent - limit, { locale, currency, digits }),
        })
      : ratio >= warnAt
        ? t('budgets.almostReached')
        : t('budgets.used', { percent: ratio });
  const left = overspent
    ? t('budgets.nothingLeft')
    : t('budgets.left', {
        amount: formatAmount(remaining, { locale, currency, digits }),
      });

  return (
    <div className="sd-budget" style={style}>
      <div className="sd-budget__header">
        <span className="sd-budget__label">
          {icon && <Icon name={icon} size={18} />}
          <span className="body">{label}</span>
          {archived && (
            <Badge>
              <span className="caption">{t('categories.archived')}</span>
            </Badge>
          )}
        </span>
        <span className={`caption sd-budget__status sd-budget__status--${tone}`}>
          {status}
        </span>
      </div>
      <div
        className={`sd-budget__track sd-budget__track--${tone}`}
        role="progressbar"
        aria-label={label}
        aria-valuemin={0}
        aria-valuemax={100}
        aria-valuenow={Math.min(100, ratio)}
        aria-valuetext={status}
      >
        <span className="sd-budget__fill" style={{ width: `${filled}%` }} />
      </div>
      <div className="sd-budget__meta">
        <span className="caption sd-muted">
          {t('budgets.spentOfLimit', {
            spent: formatAmount(spent, { locale, currency, digits }),
            limit: formatAmount(limit, { locale, currency, digits }),
          })}
        </span>
        <span className="caption sd-muted">
          {left}
          {daysLeft != null &&
            ` · ${t('budgets.daysLeft', { count: daysLeft })}`}
        </span>
      </div>
    </div>
  );
}
