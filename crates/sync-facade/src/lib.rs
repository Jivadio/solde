// SPDX-License-Identifier: AGPL-3.0-or-later
//! Narrow interface to `solde-sync` for `solde-api` and `solde-mcp`, so
//! neither reaches `solde-sync` nor `solde-secrets` (see AGENTS.md).
//!
//! Feature-gated traits share secret-free DTOs:
//!
//! - `trigger`: [`SyncTrigger`] starts an unattended sync and reads its
//!   status. This is all `solde-mcp` ever enables: the MCP server must never
//!   see credentials or 2FA challenges. Background syncs always run
//!   unattended.
//! - `intake`: [`CredentialIntake`] takes new bank credentials,
//!   [`ChallengeIntake`] surfaces and answers 2FA challenges, and
//!   [`InteractiveSync`] is the sole entry point that may yield a challenge.
//!   Only a sync requested by the connection owner through the API may carry
//!   an interactive challenge. [`ConnectionDirectory`] creates connections
//!   (sealing their credentials) and applies the source choice, and
//!   [`SyncEvents`] streams a member's sync events. All of it is for the
//!   API only.
//!
//! The interactive entry point lives in its own trait, not in
//! [`SyncTrigger`]. Cargo unifies features across a build, so the `mcp`
//! crate is compiled with `intake` in the server binary; a method gated by
//! `cfg(feature = "intake")` inside [`SyncTrigger`] would still be callable
//! through the `SyncTrigger` value `mcp` holds. With a separate trait,
//! `mcp` receives only a `SyncTrigger` implementation and has no method to
//! call, whatever features are unified. A compile-fail test pins this
//! (`tests/ui/mcp_cannot_request_interactive_sync.rs`). `cargo xtask
//! check-deps` (rule 5) additionally keeps `mcp` from reaching `intake`. The
//! M3b engine must still verify ownership engine-side (build an interactive
//! login context only for an owner-initiated job of the connection owner)
//! and prove it with an OTP-counter test on fake-bank: background callers
//! (MCP, scheduled, co-member) never start a challenge.

use std::fmt;
#[cfg(feature = "intake")]
use std::future::Future;
#[cfg(feature = "intake")]
use std::pin::Pin;

use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use solde_core_domain::{BankApplicationId, ConnectionId, HouseholdId, UserId};
#[cfg(feature = "intake")]
use zeroize::Zeroizing;

/// Who asks for an operation: one household member in one household.
///
/// Implementations scope every call to this pair (invisible objects answer
/// `NotFound`, never `Forbidden`-by-omission surprises).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Requester {
    /// The member performing the operation.
    pub user: UserId,
    /// The household the operation runs in.
    pub household: HouseholdId,
}

/// A credential string (password, OTP code): wiped from memory on drop.
///
/// It implements neither `Debug`, `Clone` nor `Serialize`, so it cannot
/// reach a log or a response by accident; it moves (never copies) into the
/// intake call that consumes it. Deserializing accepts a plain JSON string;
/// anything else fails with a fixed message that never quotes the input.
///
/// Only visible with the `intake` feature: the MCP server (`trigger` only)
/// never names this type.
#[cfg(feature = "intake")]
pub struct SecretString(Zeroizing<String>);

#[cfg(feature = "intake")]
impl SecretString {
    /// Wraps a credential string; the bytes are wiped on drop.
    pub fn new(secret: String) -> Self {
        Self(Zeroizing::new(secret))
    }

    /// Borrows the credential for the intake call that consumes it.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[cfg(feature = "intake")]
impl From<String> for SecretString {
    fn from(secret: String) -> Self {
        Self::new(secret)
    }
}

#[cfg(feature = "intake")]
impl<'de> Deserialize<'de> for SecretString {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        // serde's message would quote a rejected non-string value (an OTP
        // sent as the number `123456`); the API echoes deserialization
        // errors, so answer with a fixed text instead.
        String::deserialize(deserializer)
            .map(Self::new)
            .map_err(|_| de::Error::custom("expected the secret as a string"))
    }
}

/// New credentials for one connection, supplied by its owner.
///
/// Deserializes from `{"connection": "<uuid>", "credential": "<secret>"}`.
/// Never serialized back: credentials only flow inward. A malformed input
/// fails with a fixed message that never quotes the input.
///
/// Only visible with the `intake` feature.
#[cfg(feature = "intake")]
pub struct CredentialInput {
    /// The connection these credentials belong to.
    pub connection: ConnectionId,
    /// The credential itself (moved into the intake call).
    pub credential: SecretString,
}

#[cfg(feature = "intake")]
impl<'de> Deserialize<'de> for CredentialInput {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct Wire {
            connection: String,
            credential: SecretString,
        }

        // serde's own messages may quote the rejected value (a bare JSON
        // string body yields `invalid type: string "<the secret>"`), and the
        // API sends deserialization errors back to the client. Replace them
        // all with one fixed text that never repeats the input.
        let wire = Wire::deserialize(deserializer).map_err(|_| {
            de::Error::custom("expected an object with a `connection` id and a `credential` string")
        })?;
        let connection = wire
            .connection
            .parse::<ConnectionId>()
            .map_err(de::Error::custom)?;
        // On a bad `connection` id, `wire` (including the credential) is
        // dropped here, so the secret is wiped by `SecretString`'s drop.
        Ok(Self {
            connection,
            credential: wire.credential,
        })
    }
}

/// What a sync job looks like from the outside: status only, no secrets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncJobView {
    /// Opaque job id assigned by the engine.
    pub job_id: String,
    /// The connection being synced.
    pub connection: ConnectionId,
    /// Where the job stands.
    pub status: SyncJobStatus,
}

/// Job lifecycle states visible through the facade.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncJobStatus {
    /// Accepted, not started yet.
    Queued,
    /// Currently running.
    Running,
    /// Waiting for the connection owner: an unattended sync needed strong
    /// authentication. The job stays active, so no new job starts for the
    /// connection until the owner resumes it.
    NeedsUserAction,
    /// Finished and stored new data.
    Succeeded,
    /// Finished without storing: a permanent connector error, or a retry
    /// budget that ran out.
    Failed,
}

/// A 2FA challenge waiting for the connection owner's answer: ids, kind and,
/// for a consent page, the URL to open. Never credentials.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChallengeView {
    /// Opaque challenge id for [`ChallengeIntake::answer_challenge`].
    pub challenge_id: String,
    /// The connection the challenge belongs to.
    pub connection: ConnectionId,
    /// What the owner must do.
    pub kind: ChallengeKind,
    /// For [`ChallengeKind::Redirect`]: the page the owner must open in their
    /// browser (a bank or aggregator consent screen). Shown to the connection
    /// owner only, and only while the challenge waits; never logged, and a
    /// client must show it rather than navigate to it on its own.
    pub url: Option<String>,
    /// For [`ChallengeKind::Keypad`]: the keys to show. The answer is the
    /// clicked positions, never the digits.
    pub keypad: Option<KeypadView>,
}

/// A shuffled login keypad, as its bank shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeypadView {
    /// The ten key labels, in on-screen order (each one digit).
    pub keys: Vec<String>,
    /// How many columns the keys are laid out in.
    pub columns: u32,
}

/// The kinds of 2FA challenges the intake can surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ChallengeKind {
    /// A one-time code the owner types in.
    OneTimeCode,
    /// An approval the owner taps in the bank's own app.
    AppApproval,
    /// A consent page the owner opens in their browser; the bank then
    /// redirects back to the app's callback. The answer is that callback URL.
    Redirect,
    /// The bank's shuffled keypad: the owner taps their digits, and the
    /// answer is the clicked positions (a string of digits).
    Keypad,
}

/// Why a facade call failed. Never carries secrets or personal data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum FacadeError {
    /// Unknown id, or an object the requester cannot see. Both answer the
    /// same: one household member never learns another's private objects
    /// exist, including through errors.
    NotFound,
    /// The requester may not perform this operation.
    Forbidden,
    /// The operation cannot run right now (e.g. a sync is already running
    /// for this connection, or the connection is not its bank's active
    /// source).
    Conflict,
    /// The input does not match what the connector expects (an unknown
    /// connector, a malformed credential blob). Never says which value.
    Invalid,
    /// The bank or aggregator could not be reached, or answered something we
    /// cannot use right now: safe to retry.
    Unavailable,
}

impl fmt::Display for FacadeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FacadeError::NotFound => f.write_str("not found"),
            FacadeError::Forbidden => f.write_str("forbidden"),
            FacadeError::Conflict => f.write_str("conflict"),
            FacadeError::Invalid => f.write_str("invalid input"),
            FacadeError::Unavailable => f.write_str("unavailable"),
        }
    }
}

impl std::error::Error for FacadeError {}

/// Starts unattended syncs and reads their status (feature `trigger`).
///
/// This is the whole surface `solde-mcp` sees: a background sync never
/// starts an interactive 2FA/SCA challenge, and no method here can ask for
/// one (see [`InteractiveSync`] and the crate docs).
#[cfg(feature = "trigger")]
pub trait SyncTrigger: Send + Sync {
    /// Starts an unattended sync of `connection` for `requester`.
    ///
    /// MCP-triggered, scheduled, and non-owner syncs all enter here: the
    /// engine runs them unattended, so they never start an interactive
    /// 2FA/SCA challenge.
    fn trigger_background_sync(
        &self,
        requester: Requester,
        connection: ConnectionId,
    ) -> impl std::future::Future<Output = Result<SyncJobView, FacadeError>> + Send;

    /// Reads one job started earlier.
    fn get_job(
        &self,
        requester: Requester,
        job_id: &str,
    ) -> impl std::future::Future<Output = Result<SyncJobView, FacadeError>> + Send;
}

/// Requests an interactive sync (feature `intake`).
///
/// Reserved for the connection owner through the API: the sole facade entry
/// point that may yield a 2FA challenge. Deliberately not part of
/// [`SyncTrigger`], so a holder of a `SyncTrigger` (MCP) cannot call it
/// even when Cargo unifies `intake` into its build. Read the resulting job
/// with `SyncTrigger::get_job`.
#[cfg(feature = "intake")]
pub trait InteractiveSync: Send + Sync {
    /// Requests an interactive sync of `connection` for `requester`.
    fn request_interactive_sync(
        &self,
        requester: Requester,
        connection: ConnectionId,
    ) -> impl std::future::Future<Output = Result<SyncJobView, FacadeError>> + Send;
}

/// Takes new bank credentials (feature `intake`).
///
/// Only the connection owner may supply credentials, and only over an
/// explicit user action: intake never pulls secrets on its own.
#[cfg(feature = "intake")]
pub trait CredentialIntake: Send + Sync {
    /// Stores `input.credential` for `input.connection`.
    fn submit_credential(
        &self,
        requester: Requester,
        input: CredentialInput,
    ) -> impl std::future::Future<Output = Result<(), FacadeError>> + Send;
}

/// Surfaces 2FA challenges and takes the owner's answers (feature `intake`).
#[cfg(feature = "intake")]
pub trait ChallengeIntake: Send + Sync {
    /// The challenge currently waiting on `connection`, if any.
    fn get_challenge(
        &self,
        requester: Requester,
        connection: ConnectionId,
    ) -> impl std::future::Future<Output = Result<Option<ChallengeView>, FacadeError>> + Send;

    /// Answers a challenge previously returned by
    /// [`ChallengeIntake::get_challenge`].
    fn answer_challenge(
        &self,
        requester: Requester,
        challenge_id: &str,
        answer: SecretString,
    ) -> impl std::future::Future<Output = Result<(), FacadeError>> + Send;
}

/// A new bank connection, supplied by the member who will own it.
///
/// Deserializes from
/// `{"connector_id": "<id>", "credential": "<secret>", "application": "<uuid>"?}`.
/// Never serialized back. A malformed input fails with a fixed message that
/// never quotes the input.
///
/// Only visible with the `intake` feature.
#[cfg(feature = "intake")]
pub struct NewConnectionInput {
    /// The connector manifest id (`"fake-bank"`, ...).
    pub connector_id: String,
    /// The credential blob the connector's manifest describes (moved into
    /// the call that seals it). When `application` is set, it holds only the
    /// per-connection fields (the ASPSP choice); the application's fields are
    /// read from the stored application.
    pub credential: SecretString,
    /// A stored application whose credentials this connection reuses.
    pub application: Option<BankApplicationId>,
}

#[cfg(feature = "intake")]
impl<'de> Deserialize<'de> for NewConnectionInput {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Wire {
            connector_id: String,
            credential: SecretString,
            #[serde(default)]
            application: Option<String>,
        }

        // Same rule as `CredentialInput`: serde's messages may quote the
        // credential, so every failure gets one fixed text.
        let wire = Wire::deserialize(deserializer).map_err(|_| {
            de::Error::custom(
                "expected an object with a `connector_id` string, a `credential` string and an \
                 optional `application` id",
            )
        })?;
        let application = wire
            .application
            .map(|application| application.parse::<BankApplicationId>())
            .transpose()
            .map_err(de::Error::custom)?;
        Ok(Self {
            connector_id: wire.connector_id,
            credential: wire.credential,
            application,
        })
    }
}

/// A new bank application, supplied by the member who will own it.
///
/// Deserializes from `{"connector_id": "<id>", "name": "<label>",
/// "credential": "<secret>"}`. Never serialized back. A malformed input fails
/// with a fixed message that never quotes the input.
///
/// Only visible with the `intake` feature.
#[cfg(feature = "intake")]
pub struct NewApplicationInput {
    /// The connector manifest id the application belongs to.
    pub connector_id: String,
    /// Label chosen by the owner, to tell applications apart.
    pub name: String,
    /// The application-only fields (in Enable Banking: the application id and
    /// its signing key), moved into the call that seals them.
    pub credential: SecretString,
}

#[cfg(feature = "intake")]
impl<'de> Deserialize<'de> for NewApplicationInput {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Wire {
            connector_id: String,
            name: String,
            credential: SecretString,
        }

        let wire = Wire::deserialize(deserializer).map_err(|_| {
            de::Error::custom(
                "expected an object with a `connector_id` string, a `name` string and a \
                 `credential` string",
            )
        })?;
        Ok(Self {
            connector_id: wire.connector_id,
            name: wire.name,
            credential: wire.credential,
        })
    }
}

/// Where a bank's transactions come from (ADR-0001).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SourceKind {
    /// The bank's own connector.
    Direct,
    /// The Enable Banking aggregator.
    EnableBanking,
}

/// What a "switch to Enable Banking" proposal offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnableBankingOffer {
    /// The owner has an Enable Banking connection: they can switch now.
    Switch,
    /// No Enable Banking connection yet: the owner can set one up, then
    /// switch. Nothing is created on their behalf.
    SetUp,
}

/// The source choice of one connection, as the rules of ADR-0001 apply it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceStatus {
    /// The source the owner chose. Only that one imports anything.
    pub active: SourceKind,
    /// While the direct connector is the active source and broken (and the
    /// owner did not dismiss it): the proposal to switch.
    pub proposal: Option<EnableBankingOffer>,
}

/// Why a source choice was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum SourceChoiceError {
    /// The connection is unknown or not the requester's (see
    /// [`FacadeError`]).
    Facade(FacadeError),
    /// This source is already the active one.
    AlreadyActive,
    /// Switching to Enable Banking needs an Enable Banking connection first.
    EnableBankingRequired,
    /// The connection is an Enable Banking connection itself: it has no
    /// source to choose.
    NotADirectConnection,
}

impl From<FacadeError> for SourceChoiceError {
    fn from(err: FacadeError) -> Self {
        Self::Facade(err)
    }
}

impl fmt::Display for SourceChoiceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Facade(err) => err.fmt(f),
            Self::AlreadyActive => f.write_str("this source is already active"),
            Self::EnableBankingRequired => f.write_str("no Enable Banking connection"),
            Self::NotADirectConnection => f.write_str("not a direct connection"),
        }
    }
}

impl std::error::Error for SourceChoiceError {}

/// How stable a connector is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectorStability {
    /// Works, but the bank may break it at any time.
    Experimental,
    Stable,
}

/// What one credential field holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialFieldKind {
    /// A plain value (a login): may be shown back.
    Text,
    /// A password or code: masked, never echoed.
    Secret,
    /// A numeric code typed on a keypad: masked, digits only.
    Digits,
    /// A private key (PKCS#8 PEM): masked, never echoed.
    SigningKey,
}

/// Length bounds the intake checks on a field's value before sealing it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FieldConstraintsInfo {
    /// The value must hold exactly this many characters.
    pub exact_length: Option<usize>,
    /// The value must hold at least this many characters.
    pub min_length: Option<usize>,
    /// The value must hold at most this many characters.
    pub max_length: Option<usize>,
}

/// One input of the "add a bank" form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CredentialFieldInfo {
    /// The key in the credential blob.
    pub name: String,
    /// English label; clients translate known names.
    pub label: String,
    pub kind: CredentialFieldKind,
    /// Whether the member must fill it; a blank optional field is dropped.
    pub required: bool,
    /// Bounds the value must satisfy before the blob is sealed.
    pub constraints: FieldConstraintsInfo,
}

/// A connector the instance offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectorInfo {
    /// The manifest id, to pass when creating a connection.
    pub id: String,
    /// Brand name, not translated.
    pub display_name: String,
    /// The setup flow the app renders, as the connector declares it.
    pub setup_flow: String,
    pub stability: ConnectorStability,
    /// What the member must type, in display order.
    pub credential_fields: Vec<CredentialFieldInfo>,
}

/// A bank an aggregator can request consent from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AspspInfo {
    /// The name the bank must be given exactly: regional brands are distinct.
    pub name: String,
    /// ISO 3166-1 alpha-2 country code, uppercase.
    pub country: String,
}

/// Creates connections and applies the source choice (feature `intake`).
///
/// Reading, scheduling and deleting a connection need no secret and no sync
/// rule: they are `solde-services` use cases.
#[cfg(feature = "intake")]
pub trait ConnectionDirectory: Send + Sync {
    /// The connectors this instance offers.
    fn connectors(&self) -> Vec<ConnectorInfo>;

    /// The banks `connector_id` can request consent from, when the connector
    /// can list them. `credential` holds the form fields the lookup needs
    /// (the application id and its signing key): it is used for this call
    /// only and never stored or logged. `country` narrows the list to one
    /// ISO 3166-1 alpha-2 code.
    ///
    /// An unknown or planned connector, a malformed credential or a bank
    /// that refuses it is [`FacadeError::Invalid`]; an unreachable bank is
    /// [`FacadeError::Unavailable`].
    fn aspsps(
        &self,
        connector_id: &str,
        credential: SecretString,
        country: Option<String>,
    ) -> impl Future<Output = Result<Vec<AspspInfo>, FacadeError>> + Send;

    /// The banks a stored application can request consent from. Uses the
    /// application's sealed signing key server-side, so the key never leaves
    /// the vault. `country` narrows the list to one ISO 3166-1 alpha-2 code.
    fn aspsps_for_application(
        &self,
        requester: Requester,
        application: BankApplicationId,
        country: Option<String>,
    ) -> impl Future<Output = Result<Vec<AspspInfo>, FacadeError>> + Send;

    /// Creates an application owned by `requester`, sealing its credentials
    /// at once. Only connectors that sign requests (a signing-key field) can
    /// have one. A credential that does not hold exactly the application
    /// fields, or an unknown connector, is [`FacadeError::Invalid`]; nothing
    /// is stored.
    fn create_application(
        &self,
        requester: Requester,
        input: NewApplicationInput,
    ) -> impl Future<Output = Result<BankApplicationId, FacadeError>> + Send;

    /// Replaces an application's sealed credentials (a rotated key, a new
    /// application). Every connection reusing it is re-sealed with the new
    /// fields, so its next sync uses them. Never starts a sync or renews a
    /// consent. Needs a browser session at the API layer.
    fn replace_application_credential(
        &self,
        requester: Requester,
        application: BankApplicationId,
        credential: SecretString,
    ) -> impl Future<Output = Result<(), FacadeError>> + Send;

    /// Creates a connection owned by `requester`, sealing its credential at
    /// once, and gives it the default schedule (unattended syncs only). When
    /// `input.application` is set, the connection's own fields are merged
    /// with that application's stored fields. A credential that does not
    /// match the connector's manifest, an unknown connector, or an
    /// application of another owner is [`FacadeError::Invalid`] /
    /// [`FacadeError::NotFound`]; nothing is stored.
    fn create_connection(
        &self,
        requester: Requester,
        input: NewConnectionInput,
    ) -> impl Future<Output = Result<ConnectionId, FacadeError>> + Send;

    /// The source choice of one of `requester`'s connections.
    fn source_status(
        &self,
        requester: Requester,
        connection: ConnectionId,
    ) -> impl Future<Output = Result<SourceStatus, FacadeError>> + Send;

    /// Changes the active source on the owner's explicit request (choosing a
    /// source, or accepting the proposal). Never called by a sync.
    fn choose_source(
        &self,
        requester: Requester,
        connection: ConnectionId,
        source: SourceKind,
    ) -> impl Future<Output = Result<(), SourceChoiceError>> + Send;
}

/// Why a sync waits for its owner, as an event tells it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ActionReason {
    /// An unattended sync needed strong authentication.
    StrongAuthRequired,
    /// The saved bank session has expired.
    SessionExpired,
    /// The bank refused the code.
    ChallengeRejected,
    /// The challenge was cancelled.
    ChallengeCancelled,
    /// Nobody answered the challenge in time (five minutes).
    ChallengeExpired,
    /// The consent page's callback was refused.
    CallbackRejected,
}

/// One event of a member's sync stream. Ids, kinds and statuses only: never
/// a credential, an answer, an amount or a bank label.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum SyncEvent {
    /// A job of one of the member's connections changed state.
    Job(SyncJobView),
    /// A 2FA challenge waits for the member's answer.
    ChallengeRaised(ChallengeView),
    /// The member's answer was delivered to the waiting challenge.
    ChallengeAnswered {
        connection: ConnectionId,
        challenge_id: String,
    },
    /// The challenge is no longer waiting without being answered (timed out,
    /// or its job stopped).
    ChallengeExpired {
        connection: ConnectionId,
        challenge_id: String,
    },
    /// A job now waits for the member (also sent as a [`SyncEvent::Job`]).
    NeedsUserAction {
        connection: ConnectionId,
        job_id: String,
        reason: ActionReason,
    },
    /// The direct connector broke: a proposal to switch to Enable Banking
    /// stands. Sent once per breakage.
    SourceProposal {
        connection: ConnectionId,
        offer: EnableBankingOffer,
    },
    /// The direct connector works again: the proposal is withdrawn.
    SourceRecovered { connection: ConnectionId },
    /// The stream fell behind and some events were dropped: read the
    /// connections, jobs and challenges again.
    Lagged,
}

/// A member's subscription to their sync events.
#[cfg(feature = "intake")]
pub trait EventStream: Send {
    /// The next event, or `None` once the engine stopped.
    fn next(&mut self) -> Pin<Box<dyn Future<Output = Option<SyncEvent>> + Send + '_>>;
}

/// Streams sync events to the connection owner (feature `intake`).
#[cfg(feature = "intake")]
pub trait SyncEvents: Send + Sync {
    /// Events about `requester`'s own connections only, from now on.
    fn subscribe(&self, requester: Requester) -> Box<dyn EventStream>;
}

/// Delivers a bank's consent callback (feature `intake`).
///
/// The browser comes back from the bank without a Solde session, so this
/// entry point takes no [`Requester`]: the single-use `state` inside `query`
/// is the capability. An unknown, expired or already used state answers
/// [`FacadeError::NotFound`], like any unknown object. `query` is the raw
/// query string the bank sent (it carries the authorization code): never log
/// it.
///
/// Its own trait, not a [`ChallengeIntake`] method: the API holds it behind a
/// trait object, which the `impl Future` methods above cannot support.
#[cfg(feature = "intake")]
pub trait ConsentCallback: Send + Sync {
    fn complete_redirect<'a>(
        &'a self,
        connector_id: &'a str,
        query: SecretString,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), FacadeError>> + Send + 'a>>;
}

impl Serialize for SyncJobView {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        use serde::ser::SerializeStruct;
        let mut out = serializer.serialize_struct("SyncJobView", 3)?;
        out.serialize_field("job_id", &self.job_id)?;
        out.serialize_field("connection", &self.connection.to_string())?;
        out.serialize_field("status", &self.status)?;
        out.end()
    }
}

impl<'de> Deserialize<'de> for SyncJobView {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct Wire {
            job_id: String,
            connection: String,
            status: SyncJobStatus,
        }

        let wire = Wire::deserialize(deserializer)?;
        let connection = wire
            .connection
            .parse::<ConnectionId>()
            .map_err(de::Error::custom)?;
        Ok(Self {
            job_id: wire.job_id,
            connection,
            status: wire.status,
        })
    }
}

impl Serialize for ChallengeView {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        use serde::ser::SerializeStruct;
        let url = self.url.as_ref();
        let keypad = self.keypad.as_ref();
        let mut out = serializer.serialize_struct(
            "ChallengeView",
            3 + usize::from(url.is_some()) + usize::from(keypad.is_some()),
        )?;
        out.serialize_field("challenge_id", &self.challenge_id)?;
        out.serialize_field("connection", &self.connection.to_string())?;
        out.serialize_field("kind", &self.kind)?;
        if let Some(url) = url {
            out.serialize_field("url", url)?;
        }
        if let Some(keypad) = keypad {
            out.serialize_field("keypad", keypad)?;
        }
        out.end()
    }
}

impl<'de> Deserialize<'de> for ChallengeView {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct Wire {
            challenge_id: String,
            connection: String,
            kind: ChallengeKind,
            #[serde(default)]
            url: Option<String>,
            #[serde(default)]
            keypad: Option<KeypadView>,
        }

        let wire = Wire::deserialize(deserializer)?;
        let connection = wire
            .connection
            .parse::<ConnectionId>()
            .map_err(de::Error::custom)?;
        Ok(Self {
            challenge_id: wire.challenge_id,
            connection,
            kind: wire.kind,
            url: wire.url,
            keypad: wire.keypad,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use serde_json::json;

    fn connection() -> ConnectionId {
        ConnectionId::from_u128(0x1234_5678_1234_5678_1234_5678_1234_5678)
    }

    fn application() -> BankApplicationId {
        BankApplicationId::from_u128(0x1234_5678_1234_5678_1234_5678_1234_5678)
    }

    #[test]
    #[cfg(feature = "intake")]
    fn secret_string_deserializes_from_plain_string() {
        let parsed: SecretString =
            serde_json::from_value(json!("fake-password")).expect("valid secret");
        assert_eq!(parsed.as_str(), "fake-password");
        let owned = SecretString::from("fake-password".to_owned());
        assert_eq!(owned.as_str(), "fake-password");
    }

    #[test]
    #[cfg(feature = "intake")]
    fn credential_input_parses_connection_and_holds_secret() {
        let parsed: CredentialInput = serde_json::from_value(json!({
            "connection": "12345678-1234-5678-1234-567812345678",
            "credential": "fake-password",
        }))
        .expect("valid input");
        assert_eq!(parsed.connection, connection());
        assert_eq!(parsed.credential.as_str(), "fake-password");

        let bad: Result<CredentialInput, _> = serde_json::from_value(json!({
            "connection": "not-an-id",
            "credential": "fake-password",
        }));
        assert!(bad.is_err());
    }

    /// The repository's test canary (see `crates/secrets/tests/canary.rs`).
    #[cfg(feature = "intake")]
    const CANARY: &str = "CANARY-7f3a9c";

    #[test]
    #[cfg(feature = "intake")]
    fn credential_errors_never_echo_the_canary() {
        // The API turns a deserialization failure into a 4xx body, so the
        // error text must never repeat the credential it was parsing.
        let secret = format!("password-{CANARY}");
        let bad_inputs = [
            json!({"connection": "not-an-id", "credential": secret}),
            json!({"credential": secret}),
            json!({"connection": 7, "credential": secret}),
            json!({"connection": "12345678-1234-5678-1234-567812345678", "credential": [secret]}),
            json!({"connection": "12345678-1234-5678-1234-567812345678", "credential": {"value": secret}}),
            json!([secret]),
            json!(secret),
        ];
        for input in bad_inputs {
            let err = serde_json::from_value::<CredentialInput>(input)
                .err()
                .expect("malformed input is refused");
            assert!(!err.to_string().contains(CANARY), "{err}");
        }
        // A duplicated field, parsed from text as the API would.
        let text = format!(
            r#"{{"connection":"12345678-1234-5678-1234-567812345678","credential":"{secret}","credential":"{secret}"}}"#
        );
        let err = serde_json::from_str::<CredentialInput>(&text)
            .err()
            .expect("duplicate field is refused");
        assert!(!err.to_string().contains(CANARY), "{err}");
        // A challenge answer of the wrong type, including a one-time code
        // sent as a number (fake code).
        let err = serde_json::from_value::<SecretString>(json!([secret]))
            .err()
            .expect("non-string answer is refused");
        assert!(!err.to_string().contains(CANARY), "{err}");
        for (input, code) in [
            (json!(424242), "424242"),
            (json!({"answer": 424242}), "424242"),
            (
                json!({"connection": "12345678-1234-5678-1234-567812345678", "credential": 424242}),
                "424242",
            ),
        ] {
            let message = match serde_json::from_value::<SecretString>(input.clone()) {
                Err(err) => err.to_string(),
                Ok(_) => panic!("non-string answer is refused"),
            };
            assert!(!message.contains(code), "{message}");
            if let Err(err) = serde_json::from_value::<CredentialInput>(input) {
                assert!(!err.to_string().contains(code), "{err}");
            }
        }
    }

    #[test]
    fn views_round_trip_without_secrets() {
        let job = SyncJobView {
            job_id: "job-1".to_owned(),
            connection: connection(),
            status: SyncJobStatus::Running,
        };
        let json = serde_json::to_value(&job).expect("serializes");
        assert_eq!(
            json,
            json!({
                "job_id": "job-1",
                "connection": "12345678-1234-5678-1234-567812345678",
                "status": "running",
            })
        );
        assert_eq!(
            serde_json::from_value::<SyncJobView>(json).expect("round-trips"),
            job
        );

        let challenge = ChallengeView {
            challenge_id: "ch-1".to_owned(),
            connection: connection(),
            kind: ChallengeKind::OneTimeCode,
            url: None,
            keypad: None,
        };
        let json = serde_json::to_value(&challenge).expect("serializes");
        assert_eq!(json["kind"], json!("one_time_code"));
        assert!(json.get("url").is_none(), "a code challenge carries no URL");
        assert_eq!(
            serde_json::from_value::<ChallengeView>(json).expect("round-trips"),
            challenge
        );

        let consent = ChallengeView {
            challenge_id: "ch-2".to_owned(),
            connection: connection(),
            kind: ChallengeKind::Redirect,
            url: Some("https://bank.invalid/consent".to_owned()),
            keypad: None,
        };
        let json = serde_json::to_value(&consent).expect("serializes");
        assert_eq!(json["kind"], json!("redirect"));
        assert_eq!(json["url"], json!("https://bank.invalid/consent"));
        assert_eq!(
            serde_json::from_value::<ChallengeView>(json).expect("round-trips"),
            consent
        );

        let keypad = ChallengeView {
            challenge_id: "ch-3".to_owned(),
            connection: connection(),
            kind: ChallengeKind::Keypad,
            url: None,
            keypad: Some(KeypadView {
                keys: "4092718536"
                    .chars()
                    .map(|digit| digit.to_string())
                    .collect(),
                columns: 5,
            }),
        };
        let json = serde_json::to_value(&keypad).expect("serializes");
        assert_eq!(json["kind"], json!("keypad"));
        assert_eq!(json["keypad"]["columns"], json!(5));
        assert_eq!(
            serde_json::from_value::<ChallengeView>(json).expect("round-trips"),
            keypad
        );
    }

    #[test]
    #[cfg(feature = "intake")]
    fn new_connection_errors_never_echo_the_canary() {
        let parsed: NewConnectionInput = serde_json::from_value(json!({
            "connector_id": "fake-bank",
            "credential": "fake-password",
        }))
        .expect("valid input");
        assert_eq!(parsed.connector_id, "fake-bank");
        assert_eq!(parsed.credential.as_str(), "fake-password");

        let secret = format!("password-{CANARY}");
        for input in [
            json!({"credential": secret}),
            json!({"connector_id": 7, "credential": secret}),
            json!({"connector_id": "fake-bank", "credential": [secret]}),
            json!({"connector_id": "fake-bank", "credential": secret, "other": secret}),
            json!(secret),
        ] {
            let err = serde_json::from_value::<NewConnectionInput>(input)
                .err()
                .expect("malformed input is refused");
            assert!(!err.to_string().contains(CANARY), "{err}");
        }
    }

    #[test]
    #[cfg(feature = "intake")]
    fn new_connection_accepts_an_optional_application() {
        let parsed: NewConnectionInput = serde_json::from_value(json!({
            "connector_id": "enable-banking",
            "credential": "{\"aspsp_name\":\"Fake Bank\"}",
        }))
        .expect("application is optional");
        assert_eq!(parsed.application, None);

        let parsed: NewConnectionInput = serde_json::from_value(json!({
            "connector_id": "enable-banking",
            "credential": "{\"aspsp_name\":\"Fake Bank\"}",
            "application": "12345678-1234-5678-1234-567812345678",
        }))
        .expect("application parses");
        assert_eq!(parsed.application, Some(application()));

        let bad: Result<NewConnectionInput, _> = serde_json::from_value(json!({
            "connector_id": "enable-banking",
            "credential": "{}",
            "application": "not-an-id",
        }));
        assert!(bad.is_err());
    }

    #[test]
    fn errors_stay_generic() {
        assert_eq!(FacadeError::NotFound.to_string(), "not found");
        assert!(!FacadeError::NotFound.to_string().contains("household"));
    }
}
