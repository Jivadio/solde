// SPDX-License-Identifier: AGPL-3.0-or-later
//! Every transaction the caller may see, across all their accounts.
//!
//! The list is always paged: an installation may hold tens of thousands of
//! transactions, and the client never needs them all at once. Filters and
//! the cursor travel together, so a cursor cannot be replayed against
//! another listing.
//!
//! A category filter goes through the same picker rules as everywhere else:
//! an archived category (or another member's personal one) is not pickable
//! and answers 404, exactly like an unknown id. Its past transactions still
//! render it, and they remain visible through the other filters.

use axum::Json;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Query, State};
use solde_services::{
    TransactionCategoryFilter, TransactionListFilters, list_visible_transactions,
    transfer_counterparts,
};

use crate::auth::Auth;
use crate::dto::{ListAllTransactionsQuery, TransactionDto, TransactionsPageDto};
use crate::error::{ApiError, ErrorBody};
use crate::pagination;
use crate::routes::accounts::{categories_by_id, date};
use crate::routes::parse_id;
use crate::state::AppState;

/// Transactions returned when `limit` is omitted.
const DEFAULT_TRANSACTIONS_PAGE: u32 = 100;

/// The caller's transactions across every account they may see, newest first.
#[utoipa::path(
    get,
    path = "/api/v1/transactions",
    operation_id = "listAllTransactions",
    tag = "transactions",
    params(ListAllTransactionsQuery),
    responses(
        (status = 200, body = TransactionsPageDto, description = "OK"),
        (status = 404, body = ErrorBody, description = "Unknown category, or one the caller may not pick"),
        (status = 422, body = ErrorBody, description = "Invalid filters, limit or cursor (see `code`)"),
    )
)]
pub(crate) async fn list(
    State(state): State<AppState>,
    auth: Auth,
    query: Result<Query<ListAllTransactionsQuery>, QueryRejection>,
) -> Result<Json<TransactionsPageDto>, ApiError> {
    let Query(query) = query.map_err(|_| ApiError::InvalidQuery)?;
    let limit = query.limit.unwrap_or(DEFAULT_TRANSACTIONS_PAGE);
    let category = match (query.category_id.as_deref(), query.uncategorized) {
        (Some(_), Some(true)) => return Err(ApiError::InvalidQuery),
        (Some(id), _) => TransactionCategoryFilter::Category(parse_id(id)?),
        (None, Some(true)) => TransactionCategoryFilter::Uncategorized,
        (None, _) => TransactionCategoryFilter::Any,
    };
    let from = query.date_from.as_deref().map(date).transpose()?;
    let to = query.date_to.as_deref().map(date).transpose()?;
    let filters = TransactionListFilters { category, from, to };
    let mark = pagination::fingerprint(&[
        "transactions",
        &filter_token(category),
        &from.map(|date| date.to_string()).unwrap_or_default(),
        &to.map(|date| date.to_string()).unwrap_or_default(),
    ]);
    let after = query
        .cursor
        .as_deref()
        .map(|cursor| pagination::decode(cursor, mark))
        .transpose()?;
    let page =
        list_visible_transactions(state.store(), &auth.viewer, filters, after, limit).await?;
    let categories = categories_by_id(&state, &auth.viewer).await?;
    let transfers = transfer_counterparts(state.store(), &auth.viewer, &page.transactions).await?;
    let transactions = page
        .transactions
        .into_iter()
        .map(|transaction| {
            let category = transaction
                .category
                .and_then(|id| categories.get(&id).cloned());
            let transfer = transfers.get(&transaction.id).copied();
            TransactionDto::with_category(transaction, category).with_transfer(transfer)
        })
        .collect();
    Ok(Json(TransactionsPageDto {
        transactions,
        next_cursor: page
            .next_cursor
            .map(|cursor| pagination::encode(cursor, mark)),
    }))
}

/// The filter as text, so the cursor's fingerprint changes with it.
fn filter_token(filter: TransactionCategoryFilter) -> String {
    match filter {
        TransactionCategoryFilter::Any => "any".to_owned(),
        TransactionCategoryFilter::Uncategorized => "uncategorized".to_owned(),
        TransactionCategoryFilter::Category(id) => format!("category:{id}"),
    }
}
