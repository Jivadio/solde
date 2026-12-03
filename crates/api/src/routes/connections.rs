// SPDX-License-Identifier: AGPL-3.0-or-later
//! Bank connections, sync jobs, 2FA challenges and the sync event stream.
//!
//! A connection belongs to the member who created it: every route answers
//! `404` for another member's connection, job or challenge, exactly like an
//! unknown id (the admin role grants nothing here either). Credentials and
//! 2FA answers go straight into the sync engine's zeroizing type and are
//! sealed or consumed there: no response, event or log ever carries them.
//!
//! Routes that hand over a secret or may make the bank send a 2FA code
//! (create a connection, replace its credential, answer a challenge) need a
//! browser session. A sync requested with an API token runs unattended: it
//! never starts a challenge and ends in `needs_user_action` when the bank
//! wants one.

use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderValue, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use solde_core_domain::{ConnectionId, SyncJobId};
use solde_services::ServiceError;
use solde_sync_facade::{
    EnableBankingOffer, EventStream, FacadeError, NewConnectionInput, Requester, SourceChoiceError,
    SourceKind,
};

use crate::auth::{ApiJson, Auth, AuthVia};
use crate::error::{ApiError, ErrorBody};
use crate::routes::parse_id;
use crate::state::AppState;
use crate::sync::SyncBackend;
use crate::sync_dto::{
    ChallengeAnswerBody, ChallengeAnswerRequest, ChallengeDto, ChooseSourceRequest, ConnectionDto,
    ConnectorDto, CreateConnectionBody, CredentialBody, CredentialRequest, SetScheduleRequest,
    SyncEventDto, SyncJobDto,
};

/// How often an idle event stream sends a comment, so proxies keep it open.
const KEEP_ALIVE: Duration = Duration::from_secs(15);

pub(crate) fn backend(state: &AppState) -> Result<&Arc<dyn SyncBackend>, ApiError> {
    state.sync.as_ref().ok_or(ApiError::SyncUnavailable)
}

pub(crate) fn requester(auth: &Auth) -> Requester {
    Requester {
        user: auth.viewer.user_id(),
        household: auth.viewer.household_id(),
    }
}

pub(crate) fn require_session(auth: &Auth) -> Result<(), ApiError> {
    match auth.via {
        AuthVia::Session(_) => Ok(()),
        AuthVia::Bearer => Err(ApiError::SessionRequired),
    }
}

/// The full view of one connection the caller owns.
async fn connection_dto(
    state: &AppState,
    auth: &Auth,
    id: ConnectionId,
) -> Result<ConnectionDto, ApiError> {
    let sync = backend(state)?;
    let summary = solde_services::get_connection(state.store(), &auth.viewer, id).await?;
    let who = requester(auth);
    let source = sync.source_status(who, id).await?;
    let challenge = sync.get_challenge(who, id).await?;
    Ok(ConnectionDto::new(summary, source, challenge))
}

/// The connectors this instance offers, with the fields their credential
/// needs.
#[utoipa::path(
    get,
    path = "/api/v1/connectors",
    operation_id = "listConnectors",
    tag = "connections",
    responses(
        (status = 200, body = Vec<ConnectorDto>, description = "OK"),
        (status = 401, body = ErrorBody, description = "`unauthorized`"),
        (status = 503, body = ErrorBody, description = "`sync_unavailable`: this server runs without the sync engine"),
    )
)]
pub(crate) async fn connectors(
    State(state): State<AppState>,
    _auth: Auth,
) -> Result<Json<Vec<ConnectorDto>>, ApiError> {
    let sync = backend(&state)?;
    Ok(Json(
        sync.connectors()
            .into_iter()
            .map(ConnectorDto::from)
            .collect(),
    ))
}

/// The caller's own bank connections, oldest first. Other members'
/// connections are never listed.
#[utoipa::path(
    get,
    path = "/api/v1/connections",
    operation_id = "listConnections",
    tag = "connections",
    responses(
        (status = 200, body = Vec<ConnectionDto>, description = "OK"),
        (status = 401, body = ErrorBody, description = "`unauthorized`"),
        (status = 503, body = ErrorBody, description = "`sync_unavailable`"),
    )
)]
pub(crate) async fn list(
    State(state): State<AppState>,
    auth: Auth,
) -> Result<Json<Vec<ConnectionDto>>, ApiError> {
    let sync = backend(&state)?;
    let who = requester(&auth);
    let summaries = solde_services::list_connections(state.store(), &auth.viewer).await?;
    let mut connections = Vec::with_capacity(summaries.len());
    for summary in summaries {
        let id = summary.connection.id;
        let source = sync.source_status(who, id).await?;
        let challenge = sync.get_challenge(who, id).await?;
        connections.push(ConnectionDto::new(summary, source, challenge));
    }
    Ok(Json(connections))
}

/// Connects a bank. The credential is checked against the connector's
/// fields, sealed at once and never sent back. The connection gets an
/// automatic schedule (every six hours, unattended): sync it by hand first
/// to complete the bank's 2FA. Needs a browser session.
#[utoipa::path(
    post,
    path = "/api/v1/connections",
    operation_id = "createConnection",
    tag = "connections",
    request_body = CreateConnectionBody,
    responses(
        (status = 201, body = ConnectionDto, description = "Created"),
        (status = 403, body = ErrorBody, description = "`session_required`"),
        (status = 422, body = ErrorBody, description = "`unknown_connector`, `invalid_credential` or `invalid_body`"),
        (status = 503, body = ErrorBody, description = "`sync_unavailable`"),
    )
)]
pub(crate) async fn create(
    State(state): State<AppState>,
    auth: Auth,
    ApiJson(body): ApiJson<NewConnectionInput>,
) -> Result<(StatusCode, Json<ConnectionDto>), ApiError> {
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
        .create_connection(requester(&auth), body)
        .await
        .map_err(|err| match err {
            FacadeError::Invalid => ApiError::InvalidCredential,
            other => ApiError::Facade(other),
        })?;
    Ok((
        StatusCode::CREATED,
        Json(connection_dto(&state, &auth, id).await?),
    ))
}

/// One of the caller's connections.
#[utoipa::path(
    get,
    path = "/api/v1/connections/{connection_id}",
    operation_id = "getConnection",
    tag = "connections",
    params(("connection_id" = String, Path, format = Uuid)),
    responses(
        (status = 200, body = ConnectionDto, description = "OK"),
        (status = 404, body = ErrorBody, description = "Not found, or not the caller's"),
    )
)]
pub(crate) async fn get(
    State(state): State<AppState>,
    auth: Auth,
    Path(connection_id): Path<String>,
) -> Result<Json<ConnectionDto>, ApiError> {
    let id: ConnectionId = parse_id(&connection_id)?;
    Ok(Json(connection_dto(&state, &auth, id).await?))
}

/// Disconnects a bank: its credential, session, jobs and schedule are
/// deleted. The accounts it created and their transactions stay.
#[utoipa::path(
    delete,
    path = "/api/v1/connections/{connection_id}",
    operation_id = "deleteConnection",
    tag = "connections",
    params(("connection_id" = String, Path, format = Uuid)),
    responses(
        (status = 204, description = "Deleted"),
        (status = 404, body = ErrorBody, description = "Not found, or not the caller's"),
    )
)]
pub(crate) async fn delete(
    State(state): State<AppState>,
    auth: Auth,
    Path(connection_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let id: ConnectionId = parse_id(&connection_id)?;
    solde_services::delete_connection(state.store(), &auth.viewer, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Replaces the connection's credential (after a password change at the
/// bank). Checked, sealed at once, never sent back. Needs a browser session.
#[utoipa::path(
    put,
    path = "/api/v1/connections/{connection_id}/credential",
    operation_id = "replaceConnectionCredential",
    tag = "connections",
    params(("connection_id" = String, Path, format = Uuid)),
    request_body = CredentialBody,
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
    Path(connection_id): Path<String>,
    ApiJson(body): ApiJson<CredentialRequest>,
) -> Result<StatusCode, ApiError> {
    require_session(&auth)?;
    let id: ConnectionId = parse_id(&connection_id)?;
    let sync = backend(&state)?;
    sync.submit_credential(
        requester(&auth),
        solde_sync_facade::CredentialInput {
            connection: id,
            credential: body.credential,
        },
    )
    .await
    .map_err(|err| match err {
        FacadeError::Invalid => ApiError::InvalidCredential,
        other => ApiError::Facade(other),
    })?;
    Ok(StatusCode::NO_CONTENT)
}

/// Sets when the connection syncs on its own. Automatic syncs run
/// unattended: they never ask for 2FA.
#[utoipa::path(
    put,
    path = "/api/v1/connections/{connection_id}/schedule",
    operation_id = "setConnectionSchedule",
    tag = "connections",
    params(("connection_id" = String, Path, format = Uuid)),
    request_body = SetScheduleRequest,
    responses(
        (status = 200, body = ConnectionDto, description = "OK"),
        (status = 404, body = ErrorBody, description = "Not found, or not the caller's"),
        (status = 422, body = ErrorBody, description = "`invalid_interval` or `invalid_body`"),
    )
)]
pub(crate) async fn set_schedule(
    State(state): State<AppState>,
    auth: Auth,
    Path(connection_id): Path<String>,
    ApiJson(body): ApiJson<SetScheduleRequest>,
) -> Result<Json<ConnectionDto>, ApiError> {
    let id: ConnectionId = parse_id(&connection_id)?;
    backend(&state)?;
    solde_services::set_connection_schedule(
        state.store(),
        &auth.viewer,
        id,
        body.interval_seconds,
        body.enabled,
    )
    .await?;
    Ok(Json(connection_dto(&state, &auth, id).await?))
}

/// Chooses where the bank's transactions come from. Only the chosen source
/// imports; a sync never changes it.
#[utoipa::path(
    put,
    path = "/api/v1/connections/{connection_id}/source",
    operation_id = "chooseConnectionSource",
    tag = "connections",
    params(("connection_id" = String, Path, format = Uuid)),
    request_body = ChooseSourceRequest,
    responses(
        (status = 200, body = ConnectionDto, description = "OK"),
        (status = 404, body = ErrorBody, description = "Not found, or not the caller's"),
        (status = 409, body = ErrorBody, description = "`source_already_active`, `enable_banking_required` or `not_a_direct_connection`"),
    )
)]
pub(crate) async fn choose_source(
    State(state): State<AppState>,
    auth: Auth,
    Path(connection_id): Path<String>,
    ApiJson(body): ApiJson<ChooseSourceRequest>,
) -> Result<Json<ConnectionDto>, ApiError> {
    let id: ConnectionId = parse_id(&connection_id)?;
    let sync = backend(&state)?;
    sync.choose_source(requester(&auth), id, body.source.into())
        .await?;
    Ok(Json(connection_dto(&state, &auth, id).await?))
}

/// Accepts the standing proposal: the bank switches to Enable Banking.
#[utoipa::path(
    post,
    path = "/api/v1/connections/{connection_id}/proposal/accept",
    operation_id = "acceptSourceProposal",
    tag = "connections",
    params(("connection_id" = String, Path, format = Uuid)),
    responses(
        (status = 200, body = ConnectionDto, description = "Switched"),
        (status = 404, body = ErrorBody, description = "Not found, or not the caller's"),
        (status = 409, body = ErrorBody, description = "`no_proposal`, or `enable_banking_required` (set one up first)"),
    )
)]
pub(crate) async fn accept_proposal(
    State(state): State<AppState>,
    auth: Auth,
    Path(connection_id): Path<String>,
) -> Result<Json<ConnectionDto>, ApiError> {
    let id: ConnectionId = parse_id(&connection_id)?;
    let sync = backend(&state)?;
    let who = requester(&auth);
    match sync.source_status(who, id).await?.proposal {
        Some(EnableBankingOffer::Switch) => {}
        Some(EnableBankingOffer::SetUp) => return Err(ApiError::EnableBankingRequired),
        None => return Err(ApiError::NoProposal),
    }
    sync.choose_source(who, id, SourceKind::EnableBanking)
        .await?;
    Ok(Json(connection_dto(&state, &auth, id).await?))
}

/// Hides the proposal until the direct connector breaks again.
#[utoipa::path(
    post,
    path = "/api/v1/connections/{connection_id}/proposal/dismiss",
    operation_id = "dismissSourceProposal",
    tag = "connections",
    params(("connection_id" = String, Path, format = Uuid)),
    responses(
        (status = 204, description = "Dismissed"),
        (status = 404, body = ErrorBody, description = "Not found, or not the caller's"),
        (status = 409, body = ErrorBody, description = "`no_proposal`"),
    )
)]
pub(crate) async fn dismiss_proposal(
    State(state): State<AppState>,
    auth: Auth,
    Path(connection_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let id: ConnectionId = parse_id(&connection_id)?;
    backend(&state)?;
    match solde_services::dismiss_source_proposal(state.store(), &auth.viewer, id).await {
        Ok(()) => Ok(StatusCode::NO_CONTENT),
        Err(ServiceError::Conflict) => Err(ApiError::NoProposal),
        Err(err) => Err(err.into()),
    }
}

/// Syncs the connection now. From a browser session the sync is
/// interactive: the bank may ask for 2FA, which arrives as a
/// `challenge_raised` event and on `GET .../challenge`. With an API token it
/// runs unattended and never asks: a bank that wants 2FA leaves the job in
/// `needs_user_action`. A connection that already has a job returns that
/// job (taken over for the owner when it was queued or waiting).
#[utoipa::path(
    post,
    path = "/api/v1/connections/{connection_id}/sync",
    operation_id = "syncConnection",
    tag = "connections",
    params(("connection_id" = String, Path, format = Uuid)),
    responses(
        (status = 202, body = SyncJobDto, description = "Accepted: follow the job"),
        (status = 404, body = ErrorBody, description = "Not found, or not the caller's"),
        (status = 409, body = ErrorBody, description = "`sync_conflict`: a sync is running, or Enable Banking is the bank's source"),
    )
)]
pub(crate) async fn sync_now(
    State(state): State<AppState>,
    auth: Auth,
    Path(connection_id): Path<String>,
) -> Result<(StatusCode, Json<SyncJobDto>), ApiError> {
    let id: ConnectionId = parse_id(&connection_id)?;
    let sync = backend(&state)?;
    let who = requester(&auth);
    let job = match auth.via {
        AuthVia::Session(_) => sync.request_interactive_sync(who, id).await?,
        AuthVia::Bearer => sync.trigger_background_sync(who, id).await?,
    };
    let job_id: SyncJobId = parse_id(&job.job_id)?;
    let job = solde_services::get_sync_job(state.store(), &auth.viewer, job_id).await?;
    Ok((StatusCode::ACCEPTED, Json(job.into())))
}

/// The 2FA challenge waiting on the connection, if any (`204` otherwise):
/// the polling fallback of the `challenge_raised` event.
#[utoipa::path(
    get,
    path = "/api/v1/connections/{connection_id}/challenge",
    operation_id = "getConnectionChallenge",
    tag = "connections",
    params(("connection_id" = String, Path, format = Uuid)),
    responses(
        (status = 200, body = ChallengeDto, description = "A challenge waits"),
        (status = 204, description = "No challenge waits"),
        (status = 404, body = ErrorBody, description = "Not found, or not the caller's"),
    )
)]
pub(crate) async fn challenge(
    State(state): State<AppState>,
    auth: Auth,
    Path(connection_id): Path<String>,
) -> Result<Response, ApiError> {
    let id: ConnectionId = parse_id(&connection_id)?;
    let sync = backend(&state)?;
    Ok(match sync.get_challenge(requester(&auth), id).await? {
        Some(challenge) => Json(ChallengeDto::from(challenge)).into_response(),
        None => StatusCode::NO_CONTENT.into_response(),
    })
}

/// Answers a waiting 2FA challenge. The answer is handed to the bank's login
/// and never stored, sent back or logged. A challenge that expired (five
/// minutes) or was already answered answers `404`. Needs a browser session.
#[utoipa::path(
    post,
    path = "/api/v1/challenges/{challenge_id}/answer",
    operation_id = "answerChallenge",
    tag = "connections",
    params(("challenge_id" = String, Path, format = Uuid)),
    request_body = ChallengeAnswerBody,
    responses(
        (status = 204, description = "Delivered"),
        (status = 403, body = ErrorBody, description = "`session_required`"),
        (status = 404, body = ErrorBody, description = "Not waiting, or not the caller's"),
    )
)]
pub(crate) async fn answer_challenge(
    State(state): State<AppState>,
    auth: Auth,
    Path(challenge_id): Path<String>,
    ApiJson(body): ApiJson<ChallengeAnswerRequest>,
) -> Result<StatusCode, ApiError> {
    require_session(&auth)?;
    let sync = backend(&state)?;
    sync.answer_challenge(requester(&auth), challenge_id, body.answer)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// One sync job of the caller's connections: the polling fallback of the
/// `job` event.
#[utoipa::path(
    get,
    path = "/api/v1/sync-jobs/{job_id}",
    operation_id = "getSyncJob",
    tag = "connections",
    params(("job_id" = String, Path, format = Uuid)),
    responses(
        (status = 200, body = SyncJobDto, description = "OK"),
        (status = 404, body = ErrorBody, description = "Not found, or not the caller's"),
    )
)]
pub(crate) async fn job(
    State(state): State<AppState>,
    auth: Auth,
    Path(job_id): Path<String>,
) -> Result<Json<SyncJobDto>, ApiError> {
    let id: SyncJobId = parse_id(&job_id)?;
    let job = solde_services::get_sync_job(state.store(), &auth.viewer, id).await?;
    Ok(Json(job.into()))
}

/// The caller's sync events, as server-sent events (`text/event-stream`).
/// Each event's name equals the `type` of its JSON `data` (see
/// `SyncEventDto`); the first one is `ready`. Only the caller's own
/// connections are reported, and no event carries a secret. A comment is
/// sent every 15 seconds while idle. Nothing is replayed: on reconnecting,
/// wait for `ready`, then read the state again.
#[utoipa::path(
    get,
    path = "/api/v1/events",
    operation_id = "streamSyncEvents",
    tag = "connections",
    responses(
        (status = 200, content_type = "text/event-stream", body = SyncEventDto, description = "The stream"),
        (status = 401, body = ErrorBody, description = "`unauthorized`"),
        (status = 503, body = ErrorBody, description = "`sync_unavailable`"),
    )
)]
pub(crate) async fn events(
    State(state): State<AppState>,
    auth: Auth,
) -> Result<Response, ApiError> {
    let sync = backend(&state)?;
    // Subscribe before answering, so `ready` means nothing later is missed.
    let subscription = sync.subscribe(requester(&auth));
    let ready = futures_util::stream::once(async { Ok(event(&SyncEventDto::Ready)) });
    let stream = futures_util::stream::unfold(subscription, next_event);
    let mut response = Sse::new(futures_util::StreamExt::chain(ready, stream))
        .keep_alive(KeepAlive::new().interval(KEEP_ALIVE))
        .into_response();
    // Reverse proxies (nginx) must not buffer the stream.
    response
        .headers_mut()
        .insert("x-accel-buffering", HeaderValue::from_static("no"));
    Ok(response)
}

async fn next_event(
    mut subscription: Box<dyn EventStream>,
) -> Option<(Result<Event, Infallible>, Box<dyn EventStream>)> {
    let next = subscription.next().await?;
    Some((Ok(event(&SyncEventDto::from(next))), subscription))
}

fn event(dto: &SyncEventDto) -> Event {
    let name = dto.name();
    match Event::default().event(name).json_data(dto) {
        Ok(event) => event,
        // Serializing these plain structs cannot fail; never drop silently.
        Err(_) => Event::default()
            .event("lagged")
            .data(r#"{"type":"lagged"}"#),
    }
}

impl From<FacadeError> for ApiError {
    fn from(err: FacadeError) -> Self {
        ApiError::Facade(err)
    }
}

impl From<SourceChoiceError> for ApiError {
    fn from(err: SourceChoiceError) -> Self {
        match err {
            SourceChoiceError::AlreadyActive => ApiError::SourceAlreadyActive,
            SourceChoiceError::EnableBankingRequired => ApiError::EnableBankingRequired,
            SourceChoiceError::NotADirectConnection => ApiError::NotADirectConnection,
            SourceChoiceError::Facade(err) => ApiError::Facade(err),
            _ => ApiError::Facade(FacadeError::Conflict),
        }
    }
}
