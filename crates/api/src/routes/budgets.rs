// SPDX-License-Identifier: AGPL-3.0-or-later
//! Recurring monthly budgets: list, create, change the limit and delete.
//!
//! A budget is personal: the caller never sees another member's budget, and a
//! budget of another member answers 404, never 403. Spending is computed by
//! `services` on the caller's visible accounts only.

use axum::Json;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use solde_core_domain::{BudgetId, BudgetPeriod, CategoryId, Currency};
use solde_services::{
    NewBudgetInput, ServiceError, ValidationError, create_budget, delete_budget,
    list_budget_transactions, list_budgets, update_budget,
};

use crate::auth::{ApiJson, Auth};
use crate::dto::{
    BudgetDto, BudgetTransactionsDto, CreateBudgetRequest, ListBudgetTransactionsQuery,
    ListBudgetsQuery, UpdateBudgetRequest,
};
use crate::error::{ApiError, ErrorBody};
use crate::pagination;
use crate::routes::parse_id;
use crate::state::AppState;

fn currency(code: &str) -> Result<Currency, ApiError> {
    Currency::new(code.trim()).map_err(|_| ApiError::InvalidCurrency)
}

/// Transactions returned when `limit` is omitted.
const DEFAULT_TRANSACTIONS_PAGE: u32 = 100;

/// The caller's budgets for one calendar month, with their spending.
#[utoipa::path(
    get,
    path = "/api/v1/budgets",
    operation_id = "listBudgets",
    tag = "budgets",
    params(ListBudgetsQuery),
    responses(
        (status = 200, body = Vec<BudgetDto>, description = "OK"),
        (status = 422, body = ErrorBody, description = "Invalid period (see `code`)"),
    )
)]
pub(crate) async fn list(
    State(state): State<AppState>,
    auth: Auth,
    query: Result<Query<ListBudgetsQuery>, QueryRejection>,
) -> Result<Json<Vec<BudgetDto>>, ApiError> {
    let Query(query) = query.map_err(|_| ApiError::InvalidQuery)?;
    let budgets = list_budgets(state.store(), &auth.viewer, query.year, query.month).await?;
    Ok(Json(budgets.into_iter().map(BudgetDto::from).collect()))
}

/// Creates a recurring monthly budget for the caller.
#[utoipa::path(
    post,
    path = "/api/v1/budgets",
    operation_id = "createBudget",
    tag = "budgets",
    request_body = CreateBudgetRequest,
    responses(
        (status = 201, body = BudgetDto, description = "Created"),
        (status = 404, body = ErrorBody, description = "Category not found, or not pickable by the caller"),
        (status = 409, body = ErrorBody, description = "A budget already exists for this category"),
        (status = 422, body = ErrorBody, description = "Invalid input (see `code`)"),
    )
)]
pub(crate) async fn create(
    State(state): State<AppState>,
    auth: Auth,
    ApiJson(body): ApiJson<CreateBudgetRequest>,
) -> Result<(StatusCode, Json<BudgetDto>), ApiError> {
    let input = NewBudgetInput {
        category_id: parse_id::<CategoryId>(&body.category_id)?,
        currency: body.currency.as_deref().map(currency).transpose()?,
        limit_minor: body.limit_minor,
        year: body.year,
        month: body.month,
    };
    let budget = create_budget(state.store(), &auth.viewer, input).await?;
    Ok((StatusCode::CREATED, Json(budget.into())))
}

/// The booked expenses a budget counts, newest first.
#[utoipa::path(
    get,
    path = "/api/v1/budgets/{budget_id}/transactions",
    operation_id = "listBudgetTransactions",
    tag = "budgets",
    params(("budget_id" = String, Path, format = Uuid), ListBudgetTransactionsQuery),
    responses(
        (status = 200, body = BudgetTransactionsDto, description = "OK"),
        (status = 404, body = ErrorBody, description = "Not found, or not the caller's"),
        (status = 422, body = ErrorBody, description = "Invalid month, limit or cursor (see `code`)"),
    )
)]
pub(crate) async fn transactions(
    State(state): State<AppState>,
    auth: Auth,
    Path(budget_id): Path<String>,
    query: Result<Query<ListBudgetTransactionsQuery>, QueryRejection>,
) -> Result<Json<BudgetTransactionsDto>, ApiError> {
    let budget_id: BudgetId = parse_id(&budget_id)?;
    let Query(query) = query.map_err(|_| ApiError::InvalidQuery)?;
    let limit = query.limit.unwrap_or(DEFAULT_TRANSACTIONS_PAGE);
    // Check the month before the cursor: a cursor can only belong to a valid
    // period, so an invalid one reports the month, like the service does.
    if BudgetPeriod::new(query.year, query.month).is_none() {
        return Err(ServiceError::Invalid(ValidationError::InvalidBudgetPeriod).into());
    }
    let mark = pagination::fingerprint(&[
        "budget",
        &budget_id.to_string(),
        &query.year.to_string(),
        &query.month.to_string(),
    ]);
    let after = query
        .cursor
        .as_deref()
        .map(|cursor| pagination::decode(cursor, mark))
        .transpose()?;
    let detail = list_budget_transactions(
        state.store(),
        &auth.viewer,
        budget_id,
        query.year,
        query.month,
        after,
        limit,
    )
    .await?;
    Ok(Json(BudgetTransactionsDto::new(detail, mark)))
}

/// Changes the limit of one of the caller's budgets.
#[utoipa::path(
    patch,
    path = "/api/v1/budgets/{budget_id}",
    operation_id = "updateBudget",
    tag = "budgets",
    params(("budget_id" = String, Path, format = Uuid)),
    request_body = UpdateBudgetRequest,
    responses(
        (status = 200, body = BudgetDto, description = "Updated"),
        (status = 404, body = ErrorBody, description = "Not found, or not the caller's"),
        (status = 422, body = ErrorBody, description = "Invalid input (see `code`)"),
    )
)]
pub(crate) async fn update(
    State(state): State<AppState>,
    auth: Auth,
    Path(budget_id): Path<String>,
    ApiJson(body): ApiJson<UpdateBudgetRequest>,
) -> Result<Json<BudgetDto>, ApiError> {
    let budget_id: BudgetId = parse_id(&budget_id)?;
    let budget = update_budget(
        state.store(),
        &auth.viewer,
        budget_id,
        body.limit_minor,
        body.year,
        body.month,
    )
    .await?;
    Ok(Json(budget.into()))
}

/// Deletes one of the caller's budgets.
#[utoipa::path(
    delete,
    path = "/api/v1/budgets/{budget_id}",
    operation_id = "deleteBudget",
    tag = "budgets",
    params(("budget_id" = String, Path, format = Uuid)),
    responses(
        (status = 204, description = "Deleted"),
        (status = 404, body = ErrorBody, description = "Not found, or not the caller's"),
    )
)]
pub(crate) async fn delete(
    State(state): State<AppState>,
    auth: Auth,
    Path(budget_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let budget_id: BudgetId = parse_id(&budget_id)?;
    delete_budget(state.store(), &auth.viewer, budget_id).await?;
    Ok(StatusCode::NO_CONTENT)
}
