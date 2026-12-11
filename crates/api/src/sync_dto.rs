// SPDX-License-Identifier: AGPL-3.0-or-later
//! Wire types of the bank connection, sync job, 2FA challenge and sync event
//! routes.
//!
//! Requests carrying a credential or a 2FA answer deserialize straight into
//! the facade's zeroizing `SecretString`; the `*Body` types below only
//! describe them in the OpenAPI document. Responses and events carry ids,
//! kinds, statuses and timestamps: never a credential, an answer, a session,
//! an amount or a bank label.

use serde::{Deserialize, Serialize};
use solde_core_domain::{SyncJobStatus, SyncTriggerKind};
use solde_services::{ConnectionSummary, SyncJob, SyncSchedule};
use solde_sync_facade::{
    ActionReason, AspspInfo, ChallengeKind, ChallengeView, ConnectorInfo, ConnectorStability,
    CredentialFieldKind, EnableBankingOffer, SecretString, SourceKind, SourceStatus, SyncEvent,
    SyncJobStatus as FacadeStatus,
};
use utoipa::ToSchema;

use crate::dto::timestamp;

// --- Connectors -------------------------------------------------------

/// How stable a connector is.
#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConnectorStabilityDto {
    /// Works, but the bank may break it at any time.
    Experimental,
    Stable,
}

/// What one credential field holds.
#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CredentialFieldKindDto {
    /// A plain value (a login).
    Text,
    /// A password or code: mask it.
    Secret,
    /// A numeric code typed on a keypad: mask it, digits only.
    Digits,
    /// A private key (PKCS#8 PEM): mask it.
    SigningKey,
}

/// Length bounds the server checks on a value before sealing it.
#[derive(Debug, Clone, Copy, Default, Serialize, ToSchema)]
pub struct FieldConstraintsDto {
    /// The value must hold exactly this many characters.
    pub exact_length: Option<usize>,
    /// The value must hold at least this many characters.
    pub min_length: Option<usize>,
    /// The value must hold at most this many characters.
    pub max_length: Option<usize>,
}

/// One input of the "add a bank" form.
#[derive(Debug, Serialize, ToSchema)]
pub struct CredentialFieldDto {
    /// The key to use in the credential object.
    pub name: String,
    /// English label; translate known names.
    pub label: String,
    pub kind: CredentialFieldKindDto,
    /// Whether the member must fill it. Leave a blank optional field out of
    /// the credential object.
    pub required: bool,
    /// Bounds the server checks before sealing: outside them, the connection
    /// is refused with `invalid_credential`.
    pub constraints: FieldConstraintsDto,
}

/// A connector this instance offers.
#[derive(Debug, Serialize, ToSchema)]
pub struct ConnectorDto {
    /// Pass it as `connector_id` to create a connection.
    pub id: String,
    /// Brand name, not translated.
    pub display_name: String,
    /// The setup flow to render, as the connector declares it. An unknown
    /// flow is reported to the member, never guessed.
    pub setup_flow: String,
    pub stability: ConnectorStabilityDto,
    /// What the member must type, in display order.
    pub credential_fields: Vec<CredentialFieldDto>,
}

impl From<ConnectorInfo> for ConnectorDto {
    fn from(info: ConnectorInfo) -> Self {
        ConnectorDto {
            id: info.id,
            display_name: info.display_name,
            setup_flow: info.setup_flow,
            stability: match info.stability {
                ConnectorStability::Experimental => ConnectorStabilityDto::Experimental,
                ConnectorStability::Stable => ConnectorStabilityDto::Stable,
            },
            credential_fields: info
                .credential_fields
                .into_iter()
                .map(|field| CredentialFieldDto {
                    name: field.name,
                    label: field.label,
                    kind: match field.kind {
                        CredentialFieldKind::Text => CredentialFieldKindDto::Text,
                        CredentialFieldKind::Secret => CredentialFieldKindDto::Secret,
                        CredentialFieldKind::Digits => CredentialFieldKindDto::Digits,
                        CredentialFieldKind::SigningKey => CredentialFieldKindDto::SigningKey,
                    },
                    required: field.required,
                    constraints: FieldConstraintsDto {
                        exact_length: field.constraints.exact_length,
                        min_length: field.constraints.min_length,
                        max_length: field.constraints.max_length,
                    },
                })
                .collect(),
        }
    }
}

/// A bank an aggregator can request consent from.
#[derive(Debug, Serialize, ToSchema)]
pub struct AspspDto {
    /// The exact bank name to send as `aspsp_name`.
    pub name: String,
    /// ISO 3166-1 alpha-2 country code, to send as `aspsp_country`.
    pub country: String,
}

impl From<AspspInfo> for AspspDto {
    fn from(info: AspspInfo) -> Self {
        AspspDto {
            name: info.name,
            country: info.country,
        }
    }
}

// --- Requests ---------------------------------------------------------

/// A new bank connection (OpenAPI description only).
#[derive(ToSchema)]
#[allow(dead_code)]
pub struct CreateConnectionBody {
    /// A connector id from `GET /api/v1/connectors`.
    pub connector_id: String,
    /// The credential, as one string: a JSON object of the connector's
    /// `credential_fields` (every field filled, nothing else), serialized.
    /// When `application` is set, only the per-connection fields (the bank
    /// choice) are needed: the application's stored fields are used. Sealed
    /// at once and never sent back.
    pub credential: String,
    /// A bank application to reuse, from `GET /api/v1/bank-applications`.
    pub application: Option<String>,
}

/// A new bank application (OpenAPI description only).
#[derive(ToSchema)]
#[allow(dead_code)]
pub struct CreateApplicationBody {
    /// A connector id from `GET /api/v1/connectors` that signs its requests.
    pub connector_id: String,
    /// A label to tell applications apart.
    pub name: String,
    /// The application-only fields, as one string: a JSON object with the
    /// fields shared by every connection (in Enable Banking: `application_id`
    /// and `private_key`). Sealed at once and never sent back.
    pub credential: String,
}

/// New credentials for a bank application (OpenAPI description only).
#[derive(ToSchema)]
#[allow(dead_code)]
pub struct ReplaceApplicationCredentialBody {
    /// The application-only fields, as when creating the application. Sealed
    /// at once and never sent back. Every connection reusing the application
    /// is re-sealed with the new fields.
    pub credential: String,
}

/// The banks a stored application can request consent from (OpenAPI
/// description only).
#[derive(ToSchema)]
#[allow(dead_code)]
pub struct ListApplicationAspspsBody {
    /// Optional ISO 3166-1 alpha-2 country code, to narrow the list.
    pub country: Option<String>,
}

/// New credentials for an existing connection (OpenAPI description only).
#[derive(ToSchema)]
#[allow(dead_code)]
pub struct CredentialBody {
    /// Same form as when creating the connection. Sealed at once and never
    /// sent back.
    pub credential: String,
}

/// The wire form of [`CredentialBody`].
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CredentialRequest {
    pub(crate) credential: SecretString,
}

/// The wire form of [`ReplaceApplicationCredentialBody`].
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ApplicationCredentialRequest {
    pub(crate) credential: SecretString,
}

/// The wire form of [`ListApplicationAspspsBody`].
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ApplicationAspspsRequest {
    pub(crate) country: Option<String>,
}

/// The banks an aggregator application can request consent from (OpenAPI
/// description only).
#[derive(ToSchema)]
#[allow(dead_code)]
pub struct ListAspspsBody {
    /// The credential, as one string: a JSON object with the fields the
    /// lookup needs (the application id and its signing key). Used for this
    /// call only: never stored, never sent back.
    pub credential: String,
    /// Optional ISO 3166-1 alpha-2 country code, to narrow the list.
    pub country: Option<String>,
}

/// The wire form of [`ListAspspsBody`].
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ListAspspsRequest {
    pub(crate) credential: SecretString,
    pub(crate) country: Option<String>,
}

/// The owner's answer to a 2FA challenge (OpenAPI description only).
#[derive(ToSchema)]
#[allow(dead_code)]
pub struct ChallengeAnswerBody {
    /// The code for `one_time_code`, the callback URL the bank redirected to
    /// for `redirect`, and an empty string for `app_approval` (once the
    /// bank's app shows the approval as done). Never sent back or logged.
    pub answer: String,
}

/// The wire form of [`ChallengeAnswerBody`].
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ChallengeAnswerRequest {
    pub(crate) answer: SecretString,
}

/// When a connection syncs on its own.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SetScheduleRequest {
    /// Seconds between two automatic syncs: 3600 (one hour) to 604800 (one
    /// week).
    pub interval_seconds: u32,
    /// `false` stops automatic syncs; syncing by hand still works.
    pub enabled: bool,
}

/// Where a bank's transactions come from.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SourceDto {
    /// The bank's own connector.
    Direct,
    /// The Enable Banking aggregator.
    EnableBanking,
}

impl From<SourceKind> for SourceDto {
    fn from(source: SourceKind) -> Self {
        match source {
            SourceKind::Direct => SourceDto::Direct,
            SourceKind::EnableBanking => SourceDto::EnableBanking,
        }
    }
}

impl From<SourceDto> for SourceKind {
    fn from(source: SourceDto) -> Self {
        match source {
            SourceDto::Direct => SourceKind::Direct,
            SourceDto::EnableBanking => SourceKind::EnableBanking,
        }
    }
}

/// The source the owner chooses for the bank.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ChooseSourceRequest {
    pub source: SourceDto,
}

// --- Responses --------------------------------------------------------

/// Where a sync job stands. `queued`, `running` and `needs_user_action` are
/// active (at most one per connection); `succeeded` and `failed` are final.
#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SyncJobStatusDto {
    Queued,
    Running,
    /// Waiting for the connection owner to sync by hand (2FA needed).
    NeedsUserAction,
    Succeeded,
    Failed,
}

impl From<SyncJobStatus> for SyncJobStatusDto {
    fn from(status: SyncJobStatus) -> Self {
        match status {
            SyncJobStatus::Queued => SyncJobStatusDto::Queued,
            SyncJobStatus::Running => SyncJobStatusDto::Running,
            SyncJobStatus::NeedsUserAction => SyncJobStatusDto::NeedsUserAction,
            SyncJobStatus::Succeeded => SyncJobStatusDto::Succeeded,
            SyncJobStatus::Failed => SyncJobStatusDto::Failed,
        }
    }
}

impl From<FacadeStatus> for SyncJobStatusDto {
    fn from(status: FacadeStatus) -> Self {
        match status {
            FacadeStatus::Queued => SyncJobStatusDto::Queued,
            FacadeStatus::Running => SyncJobStatusDto::Running,
            FacadeStatus::NeedsUserAction => SyncJobStatusDto::NeedsUserAction,
            FacadeStatus::Succeeded => SyncJobStatusDto::Succeeded,
            FacadeStatus::Failed => SyncJobStatusDto::Failed,
        }
    }
}

/// How a sync job was started.
#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SyncTriggerDto {
    /// The connection's schedule.
    Scheduled,
    /// A background request (an API token or the MCP server): never 2FA.
    Mcp,
    /// The owner synced by hand: may ask for 2FA.
    UserInteractive,
}

/// One sync job.
#[derive(Debug, Serialize, ToSchema)]
pub struct SyncJobDto {
    #[schema(format = Uuid)]
    pub id: String,
    #[schema(format = Uuid)]
    pub connection_id: String,
    pub status: SyncJobStatusDto,
    pub trigger: SyncTriggerDto,
    /// How many times a worker started it (retries included).
    pub attempts: u32,
    #[schema(format = DateTime)]
    pub created_at: String,
    /// When it ended, for `succeeded` and `failed`.
    #[schema(format = DateTime)]
    pub finished_at: Option<String>,
}

impl From<SyncJob> for SyncJobDto {
    fn from(job: SyncJob) -> Self {
        SyncJobDto {
            id: job.id.to_string(),
            connection_id: job.connection_id.to_string(),
            status: job.status.into(),
            trigger: match job.trigger {
                SyncTriggerKind::Scheduled => SyncTriggerDto::Scheduled,
                SyncTriggerKind::Mcp => SyncTriggerDto::Mcp,
                SyncTriggerKind::UserInteractive => SyncTriggerDto::UserInteractive,
            },
            attempts: job.attempts,
            created_at: timestamp(job.created_at),
            finished_at: job.finished_at.map(timestamp),
        }
    }
}

/// The automatic sync schedule (unattended syncs: never 2FA).
#[derive(Debug, Serialize, ToSchema)]
pub struct ScheduleDto {
    pub interval_seconds: u32,
    pub enabled: bool,
    #[schema(format = DateTime)]
    pub next_run_at: String,
}

impl From<SyncSchedule> for ScheduleDto {
    fn from(schedule: SyncSchedule) -> Self {
        ScheduleDto {
            interval_seconds: schedule.interval_seconds,
            enabled: schedule.enabled,
            next_run_at: timestamp(schedule.next_run_at),
        }
    }
}

/// What a 2FA challenge asks for.
#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ChallengeKindDto {
    /// Type the code the bank sent.
    OneTimeCode,
    /// Approve in the bank's app, then answer with an empty string.
    AppApproval,
    /// Open `url`, consent, then answer with the URL the bank redirected to.
    Redirect,
    /// Tap your digits on the bank's keypad; answer with the clicked
    /// positions, in order, as a string of digits (for example `"409271"`).
    Keypad,
}

/// The keys of a bank's shuffled login keypad.
#[derive(Debug, Serialize, ToSchema)]
pub struct KeypadDto {
    /// The ten key labels, in on-screen order (each one digit).
    pub keys: Vec<String>,
    /// How many columns the keys are laid out in.
    pub columns: u32,
}

/// A 2FA challenge waiting for the connection owner. It expires after five
/// minutes without an answer.
#[derive(Debug, Serialize, ToSchema)]
pub struct ChallengeDto {
    #[schema(format = Uuid)]
    pub id: String,
    #[schema(format = Uuid)]
    pub connection_id: String,
    pub kind: ChallengeKindDto,
    /// For `redirect` only: the consent page. Show it as a link for the
    /// member to open; never open it on their behalf.
    pub url: Option<String>,
    /// For `keypad` only: the keys to show. The answer is the clicked
    /// positions, never the digits.
    pub keypad: Option<KeypadDto>,
}

impl From<ChallengeView> for ChallengeDto {
    fn from(challenge: ChallengeView) -> Self {
        ChallengeDto {
            id: challenge.challenge_id,
            connection_id: challenge.connection.to_string(),
            kind: match challenge.kind {
                ChallengeKind::AppApproval => ChallengeKindDto::AppApproval,
                ChallengeKind::Redirect => ChallengeKindDto::Redirect,
                ChallengeKind::Keypad => ChallengeKindDto::Keypad,
                // A one-time code, or a kind a newer engine adds: ask for text.
                _ => ChallengeKindDto::OneTimeCode,
            },
            url: challenge.url,
            keypad: challenge.keypad.map(|keypad| KeypadDto {
                keys: keypad.keys,
                columns: keypad.columns,
            }),
        }
    }
}

/// What the "switch to Enable Banking" proposal offers.
#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum OfferDto {
    /// An Enable Banking connection exists: switch with
    /// `POST /api/v1/connections/{connection_id}/proposal/accept`.
    Switch,
    /// Set up an Enable Banking connection first; nothing is created for you.
    SetUp,
}

impl From<EnableBankingOffer> for OfferDto {
    fn from(offer: EnableBankingOffer) -> Self {
        match offer {
            EnableBankingOffer::Switch => OfferDto::Switch,
            EnableBankingOffer::SetUp => OfferDto::SetUp,
        }
    }
}

/// The direct connector is broken: a standing proposal to switch the bank to
/// Enable Banking. The source never changes by itself.
#[derive(Debug, Serialize, ToSchema)]
pub struct ProposalDto {
    pub offer: OfferDto,
    /// Since when the direct connector reports itself broken.
    #[schema(format = DateTime)]
    pub broken_since: String,
}

/// One bank application the caller owns. Only metadata: its credentials never
/// leave the server.
#[derive(Debug, Serialize, ToSchema)]
pub struct ApplicationDto {
    #[schema(format = Uuid)]
    pub id: String,
    /// The connector it belongs to (see `GET /api/v1/connectors`).
    pub connector_id: String,
    /// Label chosen by the owner.
    pub name: String,
    #[schema(format = DateTime)]
    pub created_at: String,
}

impl From<solde_services::BankApplication> for ApplicationDto {
    fn from(application: solde_services::BankApplication) -> Self {
        ApplicationDto {
            id: application.id.to_string(),
            connector_id: application.connector_id,
            name: application.name,
            created_at: timestamp(application.created_at),
        }
    }
}

/// One of the caller's bank connections. Only its owner ever sees it.
#[derive(Debug, Serialize, ToSchema)]
pub struct ConnectionDto {
    #[schema(format = Uuid)]
    pub id: String,
    /// The connector it uses (see `GET /api/v1/connectors`).
    pub connector_id: String,
    /// The bank application it reuses, if any.
    #[schema(format = Uuid)]
    pub application_id: Option<String>,
    /// The source the owner chose for this bank. Only that one imports.
    pub source: SourceDto,
    pub schedule: Option<ScheduleDto>,
    /// The job occupying the connection, if any.
    pub active_job: Option<SyncJobDto>,
    /// The most recent job, whatever its status.
    pub latest_job: Option<SyncJobDto>,
    /// A 2FA challenge waiting for the owner's answer.
    pub challenge: Option<ChallengeDto>,
    /// The connection waits for its owner: sync by hand (2FA needed).
    pub needs_user_action: bool,
    /// The direct connector is broken and the owner did not dismiss the
    /// proposal.
    pub proposal: Option<ProposalDto>,
    /// When the bank announced its consent or session will stop working, in
    /// RFC 3339 UTC, or `null` when it announced nothing.
    #[schema(format = DateTime)]
    pub consent_valid_until: Option<String>,
}

impl ConnectionDto {
    pub(crate) fn new(
        summary: ConnectionSummary,
        source: SourceStatus,
        challenge: Option<ChallengeView>,
    ) -> Self {
        let needs_user_action = summary
            .active_job
            .as_ref()
            .is_some_and(|job| job.status == SyncJobStatus::NeedsUserAction);
        let proposal =
            source
                .proposal
                .zip(summary.source.direct_broken_since)
                .map(|(offer, since)| ProposalDto {
                    offer: offer.into(),
                    broken_since: timestamp(since),
                });
        ConnectionDto {
            id: summary.connection.id.to_string(),
            connector_id: summary.connection.connector_id,
            application_id: summary.application.map(|id| id.to_string()),
            source: source.active.into(),
            schedule: summary.schedule.map(ScheduleDto::from),
            active_job: summary.active_job.map(SyncJobDto::from),
            latest_job: summary.latest_job.map(SyncJobDto::from),
            challenge: challenge.map(ChallengeDto::from),
            needs_user_action,
            proposal,
            consent_valid_until: summary.consent_valid_until.map(timestamp),
        }
    }
}

// --- Events -----------------------------------------------------------

/// Why a job waits for its owner.
#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ActionReasonDto {
    /// An automatic sync needed strong authentication.
    StrongAuthRequired,
    /// The saved bank session has expired.
    SessionExpired,
    /// The bank refused the code.
    ChallengeRejected,
    /// The challenge was cancelled.
    ChallengeCancelled,
    /// Nobody answered the challenge within five minutes.
    ChallengeExpired,
    /// The consent page's callback was refused.
    CallbackRejected,
}

impl From<ActionReason> for ActionReasonDto {
    fn from(reason: ActionReason) -> Self {
        match reason {
            ActionReason::SessionExpired => ActionReasonDto::SessionExpired,
            ActionReason::ChallengeRejected => ActionReasonDto::ChallengeRejected,
            ActionReason::ChallengeCancelled => ActionReasonDto::ChallengeCancelled,
            ActionReason::ChallengeExpired => ActionReasonDto::ChallengeExpired,
            ActionReason::CallbackRejected => ActionReasonDto::CallbackRejected,
            _ => ActionReasonDto::StrongAuthRequired,
        }
    }
}

/// One event of `GET /api/v1/events`, sent as the `data` of a server-sent
/// event whose `event` name equals `type`. Events only concern the caller's
/// own connections. They carry ids and states, never a secret: read the
/// full state through the regular routes.
#[derive(Debug, Serialize, ToSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SyncEventDto {
    /// First event of every stream: the subscription is live, so state read
    /// from now on misses no later change.
    Ready,
    /// A sync job changed state.
    Job {
        #[schema(format = Uuid)]
        connection_id: String,
        #[schema(format = Uuid)]
        job_id: String,
        status: SyncJobStatusDto,
    },
    /// A 2FA challenge waits for the owner: show it now.
    ChallengeRaised {
        #[schema(format = Uuid)]
        connection_id: String,
        challenge: ChallengeDto,
    },
    /// The answer reached the bank's login (the job goes on).
    ChallengeAnswered {
        #[schema(format = Uuid)]
        connection_id: String,
        #[schema(format = Uuid)]
        challenge_id: String,
    },
    /// The challenge stopped waiting without an answer (five minutes passed,
    /// or its job stopped): close it.
    ChallengeExpired {
        #[schema(format = Uuid)]
        connection_id: String,
        #[schema(format = Uuid)]
        challenge_id: String,
    },
    /// A job now waits for its owner to sync by hand.
    NeedsUserAction {
        #[schema(format = Uuid)]
        connection_id: String,
        #[schema(format = Uuid)]
        job_id: String,
        reason: ActionReasonDto,
    },
    /// The direct connector broke: a proposal to switch to Enable Banking
    /// stands (sent once per breakage).
    SourceProposal {
        #[schema(format = Uuid)]
        connection_id: String,
        offer: OfferDto,
    },
    /// The direct connector works again: the proposal is withdrawn.
    SourceRecovered {
        #[schema(format = Uuid)]
        connection_id: String,
    },
    /// Some events were dropped (the client fell behind): read the state
    /// again.
    Lagged,
}

impl SyncEventDto {
    /// The SSE `event` name: the same as `type`.
    pub(crate) fn name(&self) -> &'static str {
        match self {
            SyncEventDto::Ready => "ready",
            SyncEventDto::Job { .. } => "job",
            SyncEventDto::ChallengeRaised { .. } => "challenge_raised",
            SyncEventDto::ChallengeAnswered { .. } => "challenge_answered",
            SyncEventDto::ChallengeExpired { .. } => "challenge_expired",
            SyncEventDto::NeedsUserAction { .. } => "needs_user_action",
            SyncEventDto::SourceProposal { .. } => "source_proposal",
            SyncEventDto::SourceRecovered { .. } => "source_recovered",
            SyncEventDto::Lagged => "lagged",
        }
    }
}

impl From<SyncEvent> for SyncEventDto {
    fn from(event: SyncEvent) -> Self {
        match event {
            SyncEvent::Job(job) => SyncEventDto::Job {
                connection_id: job.connection.to_string(),
                job_id: job.job_id,
                status: job.status.into(),
            },
            SyncEvent::ChallengeRaised(challenge) => SyncEventDto::ChallengeRaised {
                connection_id: challenge.connection.to_string(),
                challenge: challenge.into(),
            },
            SyncEvent::ChallengeAnswered {
                connection,
                challenge_id,
            } => SyncEventDto::ChallengeAnswered {
                connection_id: connection.to_string(),
                challenge_id,
            },
            SyncEvent::ChallengeExpired {
                connection,
                challenge_id,
            } => SyncEventDto::ChallengeExpired {
                connection_id: connection.to_string(),
                challenge_id,
            },
            SyncEvent::NeedsUserAction {
                connection,
                job_id,
                reason,
            } => SyncEventDto::NeedsUserAction {
                connection_id: connection.to_string(),
                job_id,
                reason: reason.into(),
            },
            SyncEvent::SourceProposal { connection, offer } => SyncEventDto::SourceProposal {
                connection_id: connection.to_string(),
                offer: offer.into(),
            },
            SyncEvent::SourceRecovered { connection } => SyncEventDto::SourceRecovered {
                connection_id: connection.to_string(),
            },
            // `Lagged`, or an event a newer engine adds: tell the client to
            // read the state again rather than drop it silently.
            _ => SyncEventDto::Lagged,
        }
    }
}
