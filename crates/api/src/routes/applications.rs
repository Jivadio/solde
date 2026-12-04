// SPDX-License-Identifier: AGPL-3.0-or-later
//! Bank applications: one set of application credentials an owner reuses
//! across several bank connections (for example one Enable Banking
//! application).
//!
//! Applications are owner-scoped exactly like connections: another member's
//! application answers `404`, never `403`. No response carries its
//! credentials, and only a browser session may submit or replace them.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use solde_core_domain::BankApplicationId;
use solde_services::ServiceError;
use solde_sync_facade::{FacadeError, NewApplicationInput};

use crate::auth::{ApiJson, Auth};
use crate::error::{ApiError, ErrorBody};
use crate::routes::connections::{backend, requester, require_session};
use crate::routes::parse_id;
use crate::state::AppState;
use crate::sync_dto::{
    ApplicationAspspsRequest, ApplicationCredentialRequest, ApplicationDto, AspspDto,
    CreateApplicationBody, ListApplicationAspspsBody, ReplaceApplicationCredentialBody,
};

/// The caller's own bank applications, oldest first. Other members'
/// applications are never listed.
#[utoipa::path(
    get,
    path = "/api/v1/bank-applications",
    operation_id = "listBankApplications",
    tag = "connections",
    responses(
        (status = 200, body = Vec<ApplicationDto>, description = "OK"),
        (status = 401, body = ErrorBody, description = "`unauthorized`"),
        (status = 503, body = ErrorBody, description = "`sync_unavailable`"),
    )
)]
pub(crate) async fn list(
    State(state): State<AppState>,
    auth: Auth,
) -> Result<Json<Vec<ApplicationDto>>, ApiError> {
    backend(&state)?;
    let applications = solde_services::list_bank_applications(state.store(), &auth.viewer).await?;
    Ok(Json(
        applications.into_iter().map(ApplicationDto::from).collect(),
    ))
}

/// Creates a bank application. Its credentials are checked, sealed at once
/// and never sent back. Needs a browser session.
#[utoipa::path(
    post,
    path = "/api/v1/bank-applications",
    operation_id = "createBankApplication",
    tag = "connections",
    request_body = CreateApplicationBody,
    responses(
        (status = 201, body = ApplicationDto, description = "Created"),
        (status = 403, body = ErrorBody, description = "`session_required`"),
        (status = 422, body = ErrorBody, description = "`unknown_connector`, `invalid_credential` or `invalid_body`"),
        (status = 503, body = ErrorBody, description = "`sync_unavailable`"),
    )
)]
pub(crate) async fn create(
    State(state): State<AppState>,
    auth: Auth,
    ApiJson(body): ApiJson<NewApplicationInput>,
) -> Result<(StatusCode, Json<ApplicationDto>), ApiError> {
    require_session(&auth)?;
    let sync = backend(&state)?;
    if !sync
        .connectors()
        .iter()
        .any(|connector| connector.id == body.connector_id)
    {
        return Err(ApiError::UnknownConnector);
    }
    let id = sync
        .create_application(requester(&auth), body)
        .await
        .map_err(|err| match err {
            FacadeError::Invalid => ApiError::InvalidCredential,
            other => ApiError::Facade(other),
        })?;
    let application = solde_services::get_bank_application(state.store(), &auth.viewer, id).await?;
    Ok((StatusCode::CREATED, Json(ApplicationDto::from(application))))
}

/// Deletes a bank application. An application still used by a connection
/// answers `409`: delete or detach those connections first.
#[utoipa::path(
    delete,
    path = "/api/v1/bank-applications/{application_id}",
    operation_id = "deleteBankApplication",
    tag = "connections",
    params(("application_id" = String, Path, format = Uuid)),
    responses(
        (status = 204, description = "Deleted"),
        (status = 404, body = ErrorBody, description = "Not found, or not the caller's"),
        (status = 409, body = ErrorBody, description = "`application_in_use`"),
    )
)]
pub(crate) async fn delete(
    State(state): State<AppState>,
    auth: Auth,
    Path(application_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let id: BankApplicationId = parse_id(&application_id)?;
    backend(&state)?;
    match solde_services::delete_bank_application(state.store(), &auth.viewer, id).await {
        Ok(()) => Ok(StatusCode::NO_CONTENT),
        Err(ServiceError::Conflict) => Err(ApiError::ApplicationInUse),
        Err(err) => Err(err.into()),
    }
}

/// Replaces the application's credentials (a rotated key, a new
/// application). Every connection reusing it is re-sealed with the new
/// fields; nothing is synced and no consent is renewed. Needs a browser
/// session.
#[utoipa::path(
    put,
    path = "/api/v1/bank-applications/{application_id}/credential",
    operation_id = "replaceBankApplicationCredential",
    tag = "connections",
    params(("application_id" = String, Path, format = Uuid)),
    request_body = ReplaceApplicationCredentialBody,
    responses(
        (status = 204, description = "Stored"),
        (status = 403, body = ErrorBody, description = "`session_required`"),
        (status = 404, body = ErrorBody, description = "Not found, or not the caller's"),
        (status = 422, body = ErrorBody, description = "`invalid_credential` or `invalid_body`"),
    )
)]
pub(crate) async fn replace_credential(
    State(state): State<AppState>,
    auth: Auth,
    Path(application_id): Path<String>,
    ApiJson(body): ApiJson<ApplicationCredentialRequest>,
) -> Result<StatusCode, ApiError> {
    require_session(&auth)?;
    let id: BankApplicationId = parse_id(&application_id)?;
    let sync = backend(&state)?;
    sync.replace_application_credential(requester(&auth), id, body.credential)
        .await
        .map_err(|err| match err {
            FacadeError::Invalid => ApiError::InvalidCredential,
            other => ApiError::Facade(other),
        })?;
    Ok(StatusCode::NO_CONTENT)
}

/// The banks a stored application can request consent from, for the "add a
/// bank" form. The application's signing key never leaves the server. Needs a
/// browser session.
#[utoipa::path(
    post,
    path = "/api/v1/bank-applications/{application_id}/aspsps",
    operation_id = "listBankApplicationAspsps",
    tag = "connections",
    params(("application_id" = String, Path, format = Uuid)),
    request_body = ListApplicationAspspsBody,
    responses(
        (status = 200, body = Vec<AspspDto>, description = "OK"),
        (status = 403, body = ErrorBody, description = "`session_required`"),
        (status = 404, body = ErrorBody, description = "Not found, or not the caller's"),
        (status = 422, body = ErrorBody, description = "`invalid_credential`: the application's id or key was refused"),
        (status = 502, body = ErrorBody, description = "`bank_unavailable`: the bank could not be reached"),
        (status = 503, body = ErrorBody, description = "`sync_unavailable`"),
    )
)]
pub(crate) async fn aspsps(
    State(state): State<AppState>,
    auth: Auth,
    Path(application_id): Path<String>,
    ApiJson(body): ApiJson<ApplicationAspspsRequest>,
) -> Result<Json<Vec<AspspDto>>, ApiError> {
    require_session(&auth)?;
    let id: BankApplicationId = parse_id(&application_id)?;
    let sync = backend(&state)?;
    let banks = sync
        .aspsps_for_application(requester(&auth), id, body.country)
        .await
        .map_err(|error| match error {
            FacadeError::Invalid => ApiError::InvalidCredential,
            other => ApiError::Facade(other),
        })?;
    Ok(Json(banks.into_iter().map(AspspDto::from).collect()))
}
