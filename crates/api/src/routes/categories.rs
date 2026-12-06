// SPDX-License-Identifier: AGPL-3.0-or-later
//! Flat budget categories: the picker list, the admin view and the
//! create/rename/archive/promote operations.
//!
//! A category the caller may not pick or manage answers 404, never 403, so
//! another member's personal category never leaks.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use solde_core_domain::CategoryId;
use solde_services::{
    CategoryUpdate, ColorChoice, NewCategoryInput, ServiceError, archive_category,
    create_household_category, create_personal_category, list_all_categories, list_categories,
    promote_category, restore_category, update_category,
};

use crate::auth::{ApiJson, Auth};
use crate::dto::{
    CategoryDto, CreateCategoryRequest, PromoteCategoryRequest, UpdateCategoryRequest,
};
use crate::error::{ApiError, ErrorBody};
use crate::routes::parse_id;
use crate::state::AppState;

/// Categories the caller may pick: the household's and their own personal
/// ones, archived left out.
#[utoipa::path(
    get,
    path = "/api/v1/categories",
    operation_id = "listCategories",
    tag = "categories",
    responses((status = 200, body = Vec<CategoryDto>, description = "OK"))
)]
pub(crate) async fn list(
    State(state): State<AppState>,
    auth: Auth,
) -> Result<Json<Vec<CategoryDto>>, ApiError> {
    let categories = list_categories(state.store(), &auth.viewer).await?;
    Ok(Json(
        categories.into_iter().map(CategoryDto::from).collect(),
    ))
}

/// Every category of the household, archived and personal ones included.
/// Admins only.
#[utoipa::path(
    get,
    path = "/api/v1/categories/manage",
    operation_id = "listAllCategories",
    tag = "categories",
    responses(
        (status = 200, body = Vec<CategoryDto>, description = "OK"),
        (status = 403, body = ErrorBody, description = "Not an admin"),
    )
)]
pub(crate) async fn manage(
    State(state): State<AppState>,
    auth: Auth,
) -> Result<Json<Vec<CategoryDto>>, ApiError> {
    let categories = list_all_categories(state.store(), &auth.viewer).await?;
    Ok(Json(
        categories.into_iter().map(CategoryDto::from).collect(),
    ))
}

/// Creates a personal category, or a household one with `shared`.
#[utoipa::path(
    post,
    path = "/api/v1/categories",
    operation_id = "createCategory",
    tag = "categories",
    request_body = CreateCategoryRequest,
    responses(
        (status = 201, body = CategoryDto, description = "Created"),
        (status = 403, body = ErrorBody, description = "`shared` needs an admin"),
        (status = 422, body = ErrorBody, description = "Invalid input (see `code`)"),
    )
)]
pub(crate) async fn create(
    State(state): State<AppState>,
    auth: Auth,
    ApiJson(body): ApiJson<CreateCategoryRequest>,
) -> Result<(StatusCode, Json<CategoryDto>), ApiError> {
    let input = NewCategoryInput {
        name: body.name,
        kind: body.kind.into(),
        color: ColorChoice::parse(&body.color).map_err(ServiceError::from)?,
    };
    let category = if body.shared {
        create_household_category(state.store(), &auth.viewer, input).await?
    } else {
        create_personal_category(state.store(), &auth.viewer, input).await?
    };
    Ok((StatusCode::CREATED, Json(category.into())))
}

/// Renames, retypes or recolours a category the caller manages.
#[utoipa::path(
    patch,
    path = "/api/v1/categories/{category_id}",
    operation_id = "updateCategory",
    tag = "categories",
    params(("category_id" = String, Path, format = Uuid)),
    request_body = UpdateCategoryRequest,
    responses(
        (status = 200, body = CategoryDto, description = "Updated"),
        (status = 403, body = ErrorBody, description = "Not allowed"),
        (status = 404, body = ErrorBody, description = "Not found, or not yours"),
        (status = 422, body = ErrorBody, description = "Invalid input (see `code`)"),
    )
)]
pub(crate) async fn update(
    State(state): State<AppState>,
    auth: Auth,
    Path(category_id): Path<String>,
    ApiJson(body): ApiJson<UpdateCategoryRequest>,
) -> Result<Json<CategoryDto>, ApiError> {
    let category_id: CategoryId = parse_id(&category_id)?;
    let category = update_category(
        state.store(),
        &auth.viewer,
        category_id,
        CategoryUpdate {
            name: body.name,
            kind: body.kind.map(Into::into),
            color: body
                .color
                .map(|color| ColorChoice::parse(&color))
                .transpose()
                .map_err(ServiceError::from)?,
        },
    )
    .await?;
    Ok(Json(category.into()))
}

/// Hides a category from the pickers. Its past transactions keep it.
#[utoipa::path(
    post,
    path = "/api/v1/categories/{category_id}/archive",
    operation_id = "archiveCategory",
    tag = "categories",
    params(("category_id" = String, Path, format = Uuid)),
    responses(
        (status = 200, body = CategoryDto, description = "Archived"),
        (status = 403, body = ErrorBody, description = "Not allowed"),
        (status = 404, body = ErrorBody, description = "Not found, or not yours"),
    )
)]
pub(crate) async fn archive(
    State(state): State<AppState>,
    auth: Auth,
    Path(category_id): Path<String>,
) -> Result<Json<CategoryDto>, ApiError> {
    let category_id: CategoryId = parse_id(&category_id)?;
    let category = archive_category(state.store(), &auth.viewer, category_id).await?;
    Ok(Json(category.into()))
}

/// Shows an archived category in the pickers again.
#[utoipa::path(
    post,
    path = "/api/v1/categories/{category_id}/restore",
    operation_id = "restoreCategory",
    tag = "categories",
    params(("category_id" = String, Path, format = Uuid)),
    responses(
        (status = 200, body = CategoryDto, description = "Restored"),
        (status = 403, body = ErrorBody, description = "Not allowed"),
        (status = 404, body = ErrorBody, description = "Not found, or not yours"),
    )
)]
pub(crate) async fn restore(
    State(state): State<AppState>,
    auth: Auth,
    Path(category_id): Path<String>,
) -> Result<Json<CategoryDto>, ApiError> {
    let category_id: CategoryId = parse_id(&category_id)?;
    let category = restore_category(state.store(), &auth.viewer, category_id).await?;
    Ok(Json(category.into()))
}

/// Makes a personal category household-wide, keeping its id. Admins only,
/// and only from a transaction they can see that uses it.
#[utoipa::path(
    post,
    path = "/api/v1/categories/{category_id}/promote",
    operation_id = "promoteCategory",
    tag = "categories",
    params(("category_id" = String, Path, format = Uuid)),
    request_body = PromoteCategoryRequest,
    responses(
        (status = 200, body = CategoryDto, description = "Shared with the household"),
        (status = 403, body = ErrorBody, description = "Not an admin"),
        (status = 404, body = ErrorBody, description = "Not found, not visible, or not used by that transaction"),
    )
)]
pub(crate) async fn promote(
    State(state): State<AppState>,
    auth: Auth,
    Path(category_id): Path<String>,
    ApiJson(body): ApiJson<PromoteCategoryRequest>,
) -> Result<Json<CategoryDto>, ApiError> {
    let category_id: CategoryId = parse_id(&category_id)?;
    let transaction_id: solde_core_domain::TransactionId = parse_id(&body.transaction_id)?;
    let category =
        promote_category(state.store(), &auth.viewer, category_id, transaction_id).await?;
    Ok(Json(category.into()))
}
