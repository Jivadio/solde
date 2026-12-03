// SPDX-License-Identifier: AGPL-3.0-or-later
//! Bank consent callbacks.
//!
//! The bank sends the owner's browser back here after a consent page. That
//! request carries no Solde session — it comes from another origin — so the
//! route is public: the single-use `state` in the query is the capability.
//! It answers the same neutral 404 for an unknown, expired or already used
//! state, and never echoes the bank's code.
//!
//! No rate limit is applied, by design: the state carries about 148 random
//! bits and expires with the job, so guessing is not practical, while
//! legitimate bank redirects may arrive through shared proxy addresses.

use axum::Json;
use axum::extract::{Path, RawQuery, State};
use serde::Serialize;
use solde_sync_facade::{FacadeError, SecretString};
use utoipa::ToSchema;

use crate::auth::{ApiJson, Auth};
use crate::error::{ApiError, ErrorBody};
use crate::routes::connections::{backend, require_session};
use crate::state::AppState;
use crate::sync_dto::{AspspDto, ListAspspsBody, ListAspspsRequest};

/// What the browser gets once the consent came back.
#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct ConsentReceived {
    /// Always `"received"`: the bank's answer was handed to the connector.
    pub status: &'static str,
}

/// Receives the bank's consent redirect.
///
/// `connector_id` is the connector's manifest id (the one registered with the
/// bank in the redirect URL), not a connection id. The query is forwarded as
/// the bank sent it: the connector checks the `state` (constant-time) and
/// reads `code` or `error` from it.
#[utoipa::path(
    get,
    path = "/api/v1/connectors/{connector_id}/callback",
    operation_id = "connectorConsentCallback",
    tag = "connectors",
    security(()),
    params(
        ("connector_id" = String, Path, description = "Connector manifest id, e.g. `enable-banking`"),
        ("state" = Option<String>, Query, description = "The single-use state Solde sent with the consent URL"),
        ("code" = Option<String>, Query, description = "The authorization code, when the owner consented"),
        ("error" = Option<String>, Query, description = "`access_denied` and friends, when the owner refused"),
    ),
    responses(
        (status = 200, body = ConsentReceived, description = "Consent received"),
        (status = 404, body = ErrorBody, description = "`not_found`: unknown, expired or already used consent"),
    )
)]
pub(crate) async fn callback(
    State(state): State<AppState>,
    Path(connector_id): Path<String>,
    RawQuery(query): RawQuery,
) -> Result<Json<ConsentReceived>, ApiError> {
    let Some(consent) = state.config.consent.as_ref() else {
        return Err(ApiError::Service(solde_services::ServiceError::NotFound));
    };
    // The raw query carries the authorization code: hand it over as a secret,
    // and never log it here.
    let query = SecretString::new(query.unwrap_or_default());
    consent
        .complete_redirect(&connector_id, query)
        .await
        .map_err(|_| ApiError::Service(solde_services::ServiceError::NotFound))?;
    Ok(Json(ConsentReceived { status: "received" }))
}

/// The banks an aggregator application can request consent from, for the
/// "add a bank" form. Needs a browser session: the body carries the
/// application's signing key, which is used to sign this one request and is
/// never stored, logged or sent back.
#[utoipa::path(
    post,
    path = "/api/v1/connectors/{connector_id}/aspsps",
    operation_id = "listAspsps",
    tag = "connectors",
    request_body = ListAspspsBody,
    params(
        ("connector_id" = String, Path, description = "Connector manifest id, e.g. `enable-banking`"),
    ),
    responses(
        (status = 200, body = Vec<AspspDto>, description = "OK"),
        (status = 403, body = ErrorBody, description = "`session_required`"),
        (status = 422, body = ErrorBody, description = "`invalid_credential`: the application id or key was refused"),
        (status = 502, body = ErrorBody, description = "`bank_unavailable`: the bank could not be reached"),
        (status = 503, body = ErrorBody, description = "`sync_unavailable`"),
    )
)]
pub(crate) async fn aspsps(
    State(state): State<AppState>,
    auth: Auth,
    Path(connector_id): Path<String>,
    ApiJson(body): ApiJson<ListAspspsRequest>,
) -> Result<Json<Vec<AspspDto>>, ApiError> {
    require_session(&auth)?;
    let sync = backend(&state)?;
    let banks = sync
        .aspsps(&connector_id, body.credential, body.country)
        .await
        .map_err(|error| match error {
            FacadeError::Invalid => ApiError::InvalidCredential,
            other => ApiError::Facade(other),
        })?;
    Ok(Json(banks.into_iter().map(AspspDto::from).collect()))
}
