// SPDX-License-Identifier: AGPL-3.0-or-later
//! Manual transactions: record and list.

use solde_core_domain::{
    AccountId, Action, CategoryId, Date, Money, Transaction, TransactionStatus,
};
use solde_storage::{
    NewTransaction, Store, TransactionCategoryFilter, TransactionCursor, TransactionListFilters,
};

use crate::categories::ensure_pickable;
use crate::error::check_amount;
use crate::viewer::{account_for, visible_account_ids};
use crate::{ServiceError, ValidationError, Viewer};

/// Largest page [`list_transactions`] returns.
pub const MAX_TRANSACTIONS_PAGE: u32 = 1000;

/// Longest label, in characters.
const MAX_LABEL_CHARS: usize = 500;

/// A transaction entered by hand. The amount (integer minor units) must be
/// in the account's currency.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewManualTransaction {
    pub booking_date: Date,
    pub value_date: Option<Date>,
    pub amount: Money,
    pub label: String,
    pub status: TransactionStatus,
    /// Category to assign right away, if any. Must be pickable by the viewer.
    pub category: Option<CategoryId>,
}

/// Records a manual transaction. Needs [`Write`](solde_core_domain::Permission::Write)
/// or [`Owner`](solde_core_domain::Permission::Owner):
/// [`ServiceError::Forbidden`] for a read-only viewer,
/// [`ServiceError::NotFound`] for an account the viewer cannot see,
/// [`ValidationError::AmountOutOfRange`] beyond
/// ±[`MAX_AMOUNT_MINOR`](crate::MAX_AMOUNT_MINOR).
pub async fn create_transaction(
    store: &dyn Store,
    viewer: &Viewer,
    account_id: AccountId,
    input: NewManualTransaction,
) -> Result<Transaction, ServiceError> {
    let (account, _) = account_for(store, viewer, account_id, Action::AddManualTransaction).await?;
    if input.amount.currency() != account.currency {
        return Err(ValidationError::CurrencyMismatch.into());
    }
    check_amount(input.amount.amount_minor())?;
    let label = input.label.trim();
    if label.is_empty() {
        return Err(ValidationError::EmptyLabel.into());
    }
    if label.chars().count() > MAX_LABEL_CHARS {
        return Err(ValidationError::LabelTooLong.into());
    }
    if let Some(category) = input.category {
        ensure_pickable(store, viewer, category).await?;
    }
    // The store checks the viewer's grant again, atomically with the
    // insert: an owner may have revoked or demoted them meanwhile.
    Ok(store
        .create_transaction(
            viewer.user_id(),
            NewTransaction {
                account_id,
                booking_date: input.booking_date,
                value_date: input.value_date,
                amount: input.amount,
                label: label.to_owned(),
                status: input.status,
                category: input.category,
            },
        )
        .await?)
}

/// The `limit` most recent transactions of an account (1 to
/// [`MAX_TRANSACTIONS_PAGE`]). Any permission on the account is enough;
/// [`ServiceError::NotFound`] for an account the viewer cannot see.
pub async fn list_transactions(
    store: &dyn Store,
    viewer: &Viewer,
    account_id: AccountId,
    limit: u32,
) -> Result<Vec<Transaction>, ServiceError> {
    if limit == 0 || limit > MAX_TRANSACTIONS_PAGE {
        return Err(ValidationError::InvalidLimit.into());
    }
    account_for(store, viewer, account_id, Action::View).await?;
    Ok(store.list_transactions(account_id, limit).await?)
}

/// One page of every transaction the viewer may see: on all the accounts
/// they hold any permission on, newest first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransactionPage {
    pub transactions: Vec<Transaction>,
    /// Position of the next page, when one exists.
    pub next_cursor: Option<TransactionCursor>,
}

/// Every transaction on the viewer's visible accounts, newest booking date
/// first, in pages of at most `limit` rows (1 to [`MAX_TRANSACTIONS_PAGE`]).
///
/// `filters` keep a category (or only the uncategorized rows) and an
/// inclusive booking-date range: a category the viewer may not pick answers
/// [`ServiceError::NotFound`], exactly like an unknown one, and a range
/// whose start is after its end is
/// [`ValidationError::InvalidDateRange`]. `after` is the previous page's
/// [`TransactionPage::next_cursor`]; it continues strictly after that row,
/// so a page never repeats one. Rows added meanwhile do not shift the walk.
pub async fn list_visible_transactions(
    store: &dyn Store,
    viewer: &Viewer,
    filters: TransactionListFilters,
    after: Option<TransactionCursor>,
    limit: u32,
) -> Result<TransactionPage, ServiceError> {
    if limit == 0 || limit > MAX_TRANSACTIONS_PAGE {
        return Err(ValidationError::InvalidLimit.into());
    }
    if matches!(
        (filters.from, filters.to),
        (Some(from), Some(to)) if from > to
    ) {
        return Err(ValidationError::InvalidDateRange.into());
    }
    if let TransactionCategoryFilter::Category(id) = filters.category {
        ensure_pickable(store, viewer, id).await?;
    }
    let accounts: Vec<AccountId> = visible_account_ids(store, viewer)
        .await?
        .keys()
        .copied()
        .collect();
    let mut transactions = store
        .list_transactions_in_accounts(&accounts, filters, after, limit.saturating_add(1))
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
    Ok(TransactionPage {
        transactions,
        next_cursor,
    })
}
