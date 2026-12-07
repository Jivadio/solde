// SPDX-License-Identifier: AGPL-3.0-or-later
//! Monthly budgets: one member's spending limit on one category, in one
//! currency, for one calendar month.
//!
//! A budget is personal: it belongs to exactly one member, and it only counts
//! the transactions of the accounts that member may see. The same shared
//! account therefore feeds the budgets of every member who can see it.
//!
//! Amounts are integer minor units (`i64`), never floats. The limit is
//! positive; spending is positive too, even though the transactions that make
//! it are debits (negative amounts). `services` computes spending from the
//! visible accounts; this module only carries the validated period and limit.

use std::fmt;

use crate::date::Date;
use crate::ids::{BudgetId, CategoryId, UserId};
use crate::money::{Currency, Money};

/// A calendar month, with the half-open day range `[start, end)` a budget
/// aggregates over.
///
/// Years 0000-9999 only (the store's Q-DATE rule for booking dates). December
/// 9999 has no upper bound, because its next month would be outside the
/// supported range.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BudgetPeriod {
    year: i32,
    month: u8,
    start: Date,
    end: Option<Date>,
}

impl BudgetPeriod {
    /// The month `year`-`month` (1 to 12), or `None` outside years 0000-9999
    /// or months 1-12.
    pub fn new(year: i32, month: u8) -> Option<Self> {
        if !(0..=9999).contains(&year) || !(1..=12).contains(&month) {
            return None;
        }
        let start = Date::from_ymd(year, month, 1)?;
        let (end_year, end_month) = if month == 12 {
            (year + 1, 1)
        } else {
            (year, month + 1)
        };
        // December 9999 has no representable next month inside the Q-DATE
        // range the store accepts: leave the range open.
        let end = if year == 9999 && month == 12 {
            None
        } else {
            Date::from_ymd(end_year, end_month, 1)
        };
        Some(Self {
            year,
            month,
            start,
            end,
        })
    }

    pub fn year(self) -> i32 {
        self.year
    }

    pub fn month(self) -> u8 {
        self.month
    }

    /// First day of the month, inclusive.
    pub fn start(self) -> Date {
        self.start
    }

    /// First day of the next month, exclusive. `None` for December 9999.
    pub fn end(self) -> Option<Date> {
        self.end
    }
}

/// A member's recurring monthly spending limit on one category.
///
/// The limit applies to every calendar month until the member changes or
/// deletes it; it is not tied to one month.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Budget {
    pub id: BudgetId,
    pub user_id: UserId,
    pub category_id: CategoryId,
    /// The currency this budget counts. Transactions in another currency are
    /// left out, never converted: Solde has no exchange rates.
    pub limit: Money,
}

/// Why a [`Budget`] cannot be built.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InvalidBudget {
    /// The limit must be a positive amount.
    NonPositiveLimit,
}

impl fmt::Display for InvalidBudget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            InvalidBudget::NonPositiveLimit => "a budget limit must be positive",
        })
    }
}

impl std::error::Error for InvalidBudget {}

impl Budget {
    /// A budget whose limit is strictly positive.
    pub fn new(
        id: BudgetId,
        user_id: UserId,
        category_id: CategoryId,
        limit: Money,
    ) -> Result<Self, InvalidBudget> {
        if limit.amount_minor() <= 0 {
            return Err(InvalidBudget::NonPositiveLimit);
        }
        Ok(Self {
            id,
            user_id,
            category_id,
            limit,
        })
    }

    /// The currency of the limit.
    pub fn currency(&self) -> Currency {
        self.limit.currency()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn periods_have_half_open_month_bounds() {
        let january = BudgetPeriod::new(2026, 1).expect("valid month");
        assert_eq!(january.start(), Date::from_ymd(2026, 1, 1).expect("date"));
        assert_eq!(
            january.end(),
            Some(Date::from_ymd(2026, 2, 1).expect("date"))
        );

        let december = BudgetPeriod::new(2026, 12).expect("valid month");
        assert_eq!(december.start(), Date::from_ymd(2026, 12, 1).expect("date"));
        assert_eq!(
            december.end(),
            Some(Date::from_ymd(2027, 1, 1).expect("date"))
        );

        // December 9999 cannot name a next month inside the Q-DATE range.
        let last = BudgetPeriod::new(9999, 12).expect("valid month");
        assert_eq!(last.end(), None);
    }

    #[test]
    fn rejects_impossible_periods() {
        assert_eq!(BudgetPeriod::new(-1, 1), None);
        assert_eq!(BudgetPeriod::new(10_000, 1), None);
        assert_eq!(BudgetPeriod::new(2026, 0), None);
        assert_eq!(BudgetPeriod::new(2026, 13), None);
    }

    #[test]
    fn limits_are_positive() {
        let id = BudgetId::from_u128(1);
        let user = UserId::from_u128(2);
        let category = CategoryId::from_u128(3);
        let zero = Money::from_minor(0, Currency::EUR);
        assert_eq!(
            Budget::new(id, user, category, zero),
            Err(InvalidBudget::NonPositiveLimit)
        );
        let limit = Money::from_minor(40_000, Currency::EUR);
        assert!(Budget::new(id, user, category, limit).is_ok());
    }
}
