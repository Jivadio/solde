// SPDX-License-Identifier: AGPL-3.0-or-later
//! Monthly budgets: one member's spending limit on one category.
//!
//! # Rules
//!
//! - A budget is personal. It belongs to the viewing member and counts only
//!   the accounts that member may see, through [`visible_account_ids`]. A
//!   shared account therefore feeds each of its members' budgets, while no
//!   member ever reads another member's budgets.
//! - Only booked, categorized debits count: pending transactions, income,
//!   uncategorized transactions and both sides of a detected internal
//!   transfer (ADR-0004: neither spending nor income) are left out. Spending
//!   is reported positive, even though the matching amounts are negative.
//! - A budget has its own currency. Solde has no exchange rates, so
//!   transactions in another currency are never converted or added to it.
//!   [`DEFAULT_REFERENCE_CURRENCY`] (EUR) is used when a client omits one.
//! - A budget recurs every month. Spending is measured over the half-open
//!   range of the requested calendar month, even for a budget created
//!   mid-month.
//! - The sum is exact in minor units. A result a client cannot represent
//!   exactly answers [`ValidationError::AmountOutOfRange`], never a silent
//!   truncation.

use std::collections::HashMap;

use solde_core_domain::{
    AccountId, Budget, BudgetId, BudgetPeriod, Category, CategoryId, CategoryKind, Currency, Money,
    Transaction,
};
use solde_storage::{BudgetTransactionsQuery, NewBudget, Store, StoreError, TransactionCursor};

use crate::categories::ensure_pickable;
use crate::error::MAX_AMOUNT_MINOR;
use crate::viewer::{Viewer, visible_account_ids};
use crate::{MAX_TRANSACTIONS_PAGE, ServiceError, ValidationError};

/// The reference currency used when a client creates a budget without naming
/// one. Solde does not convert: this only picks the default.
pub const DEFAULT_REFERENCE_CURRENCY: Currency = Currency::EUR;

/// What a member provides to create a budget. The budget recurs every month;
/// `year`/`month` only select the month whose spending the response reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewBudgetInput {
    pub category_id: CategoryId,
    /// `None` selects [`DEFAULT_REFERENCE_CURRENCY`].
    pub currency: Option<Currency>,
    /// Positive limit, in minor units of the budget's currency.
    pub limit_minor: i64,
    pub year: i32,
    pub month: u8,
}

/// One budget with its category and the spending it measures in one month.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BudgetProgress {
    pub budget: Budget,
    pub category: Category,
    /// The month the spending is measured over.
    pub period: BudgetPeriod,
    /// Booked debits in the budget's currency, on the viewer's visible
    /// accounts, over `period`. Positive.
    pub spent: Money,
}

/// One budget with the booked expenses it counts, for its detail screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BudgetTransactions {
    pub budget: BudgetProgress,
    /// Booked negative transactions of the budget's category, currency and
    /// month, on the viewer's visible accounts, newest first.
    pub transactions: Vec<Transaction>,
    /// Position of the next page, when one exists.
    pub next_cursor: Option<TransactionCursor>,
}

fn period(year: i32, month: u8) -> Result<BudgetPeriod, ServiceError> {
    BudgetPeriod::new(year, month).ok_or(ValidationError::InvalidBudgetPeriod.into())
}

fn check_limit(limit_minor: i64) -> Result<i64, ServiceError> {
    if limit_minor <= 0 {
        return Err(ValidationError::InvalidBudgetLimit.into());
    }
    if limit_minor > MAX_AMOUNT_MINOR {
        return Err(ValidationError::AmountOutOfRange.into());
    }
    Ok(limit_minor)
}

/// Turns the store's signed sum (debits are negative) into positive spending.
fn spending(total: i128, currency: Currency) -> Result<Money, ServiceError> {
    let spent = total
        .checked_neg()
        .ok_or(ValidationError::AmountOutOfRange)?;
    if spent < 0 {
        return Err(ValidationError::AmountOutOfRange.into());
    }
    let minor = i64::try_from(spent)
        .ok()
        .filter(|minor| *minor <= MAX_AMOUNT_MINOR)
        .ok_or(ValidationError::AmountOutOfRange)?;
    Ok(Money::from_minor(minor, currency))
}

/// Spending by budget id, restricted to the viewer's visible accounts.
async fn spending_by_budget(
    store: &dyn Store,
    viewer: &Viewer,
    budgets: &[Budget],
    period: BudgetPeriod,
) -> Result<HashMap<BudgetId, Money>, ServiceError> {
    if budgets.is_empty() {
        return Ok(HashMap::new());
    }
    let ids: Vec<BudgetId> = budgets.iter().map(|budget| budget.id).collect();
    let accounts: Vec<AccountId> = visible_account_ids(store, viewer)
        .await?
        .keys()
        .copied()
        .collect();
    let totals = store
        .budget_spending(&ids, &accounts, period.start(), period.end())
        .await?;
    let mut result = HashMap::with_capacity(budgets.len());
    for budget in budgets {
        let total = totals.get(&budget.id).copied().unwrap_or(0);
        result.insert(budget.id, spending(total, budget.currency())?);
    }
    Ok(result)
}

fn zero(currency: Currency) -> Money {
    Money::from_minor(0, currency)
}

/// The category and current spending of one budget.
async fn progress_for(
    store: &dyn Store,
    viewer: &Viewer,
    budget: Budget,
    period: BudgetPeriod,
) -> Result<BudgetProgress, ServiceError> {
    let category = store
        .get_category(budget.category_id)
        .await?
        .filter(|category| category.household_id == viewer.household_id())
        .ok_or(ServiceError::Storage(StoreError::Corrupt(
            "budget category",
        )))?;
    let single = [budget.clone()];
    let spent = spending_by_budget(store, viewer, &single, period)
        .await?
        .get(&budget.id)
        .cloned()
        .unwrap_or_else(|| zero(budget.currency()));
    Ok(BudgetProgress {
        budget,
        category,
        period,
        spent,
    })
}

/// One member's budgets for a calendar month, with their current spending.
pub async fn list_budgets(
    store: &dyn Store,
    viewer: &Viewer,
    year: i32,
    month: u8,
) -> Result<Vec<BudgetProgress>, ServiceError> {
    let period = period(year, month)?;
    let budgets = store.list_budgets(viewer.user_id()).await?;
    if budgets.is_empty() {
        return Ok(Vec::new());
    }
    let categories: HashMap<CategoryId, Category> = store
        .list_categories(viewer.household_id())
        .await?
        .into_iter()
        .map(|category| (category.id, category))
        .collect();
    let spending = spending_by_budget(store, viewer, &budgets, period).await?;
    let mut progress = Vec::with_capacity(budgets.len());
    for budget in budgets {
        let category =
            categories
                .get(&budget.category_id)
                .cloned()
                .ok_or(ServiceError::Storage(StoreError::Corrupt(
                    "budget category",
                )))?;
        let spent = spending
            .get(&budget.id)
            .cloned()
            .unwrap_or_else(|| zero(budget.currency()));
        progress.push(BudgetProgress {
            budget,
            category,
            period,
            spent,
        });
    }
    Ok(progress)
}

/// Creates a budget for the viewing member. The category must be one they may
/// pick and must be an expense category.
pub async fn create_budget(
    store: &dyn Store,
    viewer: &Viewer,
    input: NewBudgetInput,
) -> Result<BudgetProgress, ServiceError> {
    let period = period(input.year, input.month)?;
    let limit_minor = check_limit(input.limit_minor)?;
    let category = ensure_pickable(store, viewer, input.category_id).await?;
    if category.kind != CategoryKind::Expense {
        return Err(ValidationError::NotAnExpenseCategory.into());
    }
    let budget = store
        .create_budget(NewBudget {
            user_id: viewer.user_id(),
            category_id: category.id,
            currency: input.currency.unwrap_or(DEFAULT_REFERENCE_CURRENCY),
            limit_minor,
        })
        .await?;
    progress_for(store, viewer, budget, period).await
}

/// Changes the limit of one of the viewer's budgets. Another member's budget
/// answers [`ServiceError::NotFound`]. `year`/`month` select the month whose
/// spending the response reports.
pub async fn update_budget(
    store: &dyn Store,
    viewer: &Viewer,
    id: BudgetId,
    limit_minor: i64,
    year: i32,
    month: u8,
) -> Result<BudgetProgress, ServiceError> {
    let period = period(year, month)?;
    let limit_minor = check_limit(limit_minor)?;
    let budget = store
        .update_budget_limit(viewer.user_id(), id, limit_minor)
        .await?;
    progress_for(store, viewer, budget, period).await
}

/// The booked expenses a budget counts, newest first, for its detail view.
///
/// The budget must belong to the viewer; another member's answers
/// [`ServiceError::NotFound`]. Only visible accounts are queried.
pub async fn list_budget_transactions(
    store: &dyn Store,
    viewer: &Viewer,
    id: BudgetId,
    year: i32,
    month: u8,
    after: Option<TransactionCursor>,
    limit: u32,
) -> Result<BudgetTransactions, ServiceError> {
    if limit == 0 || limit > MAX_TRANSACTIONS_PAGE {
        return Err(ValidationError::InvalidLimit.into());
    }
    let period = period(year, month)?;
    let budget = store
        .get_budget(viewer.user_id(), id)
        .await?
        .ok_or(ServiceError::NotFound)?;
    let start = period.start();
    let end = period.end();
    let budget = progress_for(store, viewer, budget, period).await?;
    let accounts: Vec<AccountId> = visible_account_ids(store, viewer)
        .await?
        .keys()
        .copied()
        .collect();
    let mut transactions = store
        .list_budget_transactions(BudgetTransactionsQuery {
            user_id: viewer.user_id(),
            id,
            account_ids: &accounts,
            start,
            end,
            after,
            limit: limit.saturating_add(1),
        })
        .await?;
    let next_cursor = if transactions.len() > limit as usize {
        transactions.truncate(limit as usize);
        transactions.last().map(|transaction| TransactionCursor {
            booking_date: transaction.booking_date,
            id: transaction.id,
        })
    } else {
        None
    };
    Ok(BudgetTransactions {
        budget,
        transactions,
        next_cursor,
    })
}

/// Deletes one of the viewer's budgets. An unknown budget, or another
/// member's, answers [`ServiceError::NotFound`].
pub async fn delete_budget(
    store: &dyn Store,
    viewer: &Viewer,
    id: BudgetId,
) -> Result<(), ServiceError> {
    if store.delete_budget(viewer.user_id(), id).await? {
        Ok(())
    } else {
        Err(ServiceError::NotFound)
    }
}
