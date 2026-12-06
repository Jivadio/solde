// SPDX-License-Identifier: AGPL-3.0-or-later
//! Categorization rules: manage them, preview one retroactive application and
//! apply it.
//!
//! A rule the caller may not manage answers 404, never 403, so another
//! member's personal rule never leaks.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use solde_core_domain::{CategoryId, RuleId, TransactionId};
use solde_services::{
    NewRuleInput, RuleUpdate, apply_rule, create_rule, delete_rule, list_rules, preview_rule,
    transfer_counterparts, update_rule,
};

use crate::auth::{ApiJson, Auth};
use crate::dto::{
    ApplyRuleResponse, CreateRuleRequest, RuleDto, RulePreviewDto, TransactionDto,
    UpdateRuleRequest,
};
use crate::error::{ApiError, ErrorBody};
use crate::routes::parse_id;
use crate::state::AppState;

/// The rules the caller manages: their personal ones, and the rules of the
/// shared accounts where they can categorize.
#[utoipa::path(
    get,
    path = "/api/v1/rules",
    operation_id = "listRules",
    tag = "rules",
    responses((status = 200, body = Vec<RuleDto>, description = "OK"))
)]
pub(crate) async fn list(
    State(state): State<AppState>,
    auth: Auth,
) -> Result<Json<Vec<RuleDto>>, ApiError> {
    let rules = list_rules(state.store(), &auth.viewer).await?;
    Ok(Json(rules.into_iter().map(RuleDto::from).collect()))
}

/// Creates a rule from a transaction the caller sees. The scope follows the
/// account: personal for a private account, bound to the account when shared.
#[utoipa::path(
    post,
    path = "/api/v1/rules",
    operation_id = "createRule",
    tag = "rules",
    request_body = CreateRuleRequest,
    responses(
        (status = 201, body = RuleDto, description = "Created"),
        (status = 403, body = ErrorBody, description = "Not allowed on that account"),
        (status = 404, body = ErrorBody, description = "Transaction or category not found, or not visible"),
        (status = 422, body = ErrorBody, description = "Invalid input (see `code`)"),
    )
)]
pub(crate) async fn create(
    State(state): State<AppState>,
    auth: Auth,
    ApiJson(body): ApiJson<CreateRuleRequest>,
) -> Result<(StatusCode, Json<RuleDto>), ApiError> {
    let transaction_id: TransactionId = parse_id(&body.transaction_id)?;
    let category: CategoryId = parse_id(&body.category_id)?;
    let rule = create_rule(
        state.store(),
        &auth.viewer,
        NewRuleInput {
            transaction_id,
            category,
            terms: body.terms,
            match_mode: body.match_mode.into(),
            priority: body.priority,
        },
    )
    .await?;
    Ok((StatusCode::CREATED, Json(rule.into())))
}

/// Changes a rule the caller manages.
#[utoipa::path(
    patch,
    path = "/api/v1/rules/{rule_id}",
    operation_id = "updateRule",
    tag = "rules",
    params(("rule_id" = String, Path, format = Uuid)),
    request_body = UpdateRuleRequest,
    responses(
        (status = 200, body = RuleDto, description = "Updated"),
        (status = 404, body = ErrorBody, description = "Not found, or not yours"),
        (status = 422, body = ErrorBody, description = "Invalid input (see `code`)"),
    )
)]
pub(crate) async fn update(
    State(state): State<AppState>,
    auth: Auth,
    Path(rule_id): Path<String>,
    ApiJson(body): ApiJson<UpdateRuleRequest>,
) -> Result<Json<RuleDto>, ApiError> {
    let rule_id: RuleId = parse_id(&rule_id)?;
    let category = body
        .category_id
        .map(|id| parse_id::<CategoryId>(&id))
        .transpose()?;
    let rule = update_rule(
        state.store(),
        &auth.viewer,
        rule_id,
        RuleUpdate {
            category,
            terms: body.terms,
            match_mode: body.match_mode.map(Into::into),
            priority: body.priority,
        },
    )
    .await?;
    Ok(Json(rule.into()))
}

/// Deletes a rule the caller manages.
#[utoipa::path(
    delete,
    path = "/api/v1/rules/{rule_id}",
    operation_id = "deleteRule",
    tag = "rules",
    params(("rule_id" = String, Path, format = Uuid)),
    responses(
        (status = 204, description = "Deleted"),
        (status = 404, body = ErrorBody, description = "Not found, or not yours"),
    )
)]
pub(crate) async fn delete(
    State(state): State<AppState>,
    auth: Auth,
    Path(rule_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let rule_id: RuleId = parse_id(&rule_id)?;
    delete_rule(state.store(), &auth.viewer, rule_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The uncategorized transactions applying a rule would categorize, newest
/// first, on the caller's writable accounts only.
#[utoipa::path(
    get,
    path = "/api/v1/rules/{rule_id}/preview",
    operation_id = "previewRule",
    tag = "rules",
    params(("rule_id" = String, Path, format = Uuid)),
    responses(
        (status = 200, body = RulePreviewDto, description = "OK"),
        (status = 404, body = ErrorBody, description = "Not found, or not yours"),
    )
)]
pub(crate) async fn preview(
    State(state): State<AppState>,
    auth: Auth,
    Path(rule_id): Path<String>,
) -> Result<Json<RulePreviewDto>, ApiError> {
    let rule_id: RuleId = parse_id(&rule_id)?;
    let preview = preview_rule(state.store(), &auth.viewer, rule_id).await?;
    let transfers =
        transfer_counterparts(state.store(), &auth.viewer, &preview.transactions).await?;
    Ok(Json(RulePreviewDto {
        rule: preview.rule.into(),
        transactions: preview
            .transactions
            .into_iter()
            .map(|transaction| {
                let transfer = transfers.get(&transaction.id).copied();
                TransactionDto::with_category(transaction, None).with_transfer(transfer)
            })
            .collect(),
    }))
}

/// Applies a rule to the transactions its preview lists. A manual
/// categorization is never overwritten.
#[utoipa::path(
    post,
    path = "/api/v1/rules/{rule_id}/apply",
    operation_id = "applyRule",
    tag = "rules",
    params(("rule_id" = String, Path, format = Uuid)),
    responses(
        (status = 200, body = ApplyRuleResponse, description = "Applied"),
        (status = 404, body = ErrorBody, description = "Not found, or not yours"),
    )
)]
pub(crate) async fn apply(
    State(state): State<AppState>,
    auth: Auth,
    Path(rule_id): Path<String>,
) -> Result<Json<ApplyRuleResponse>, ApiError> {
    let rule_id: RuleId = parse_id(&rule_id)?;
    let updated = apply_rule(state.store(), &auth.viewer, rule_id).await?;
    Ok(Json(ApplyRuleResponse { updated }))
}
