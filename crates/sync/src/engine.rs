// SPDX-License-Identifier: AGPL-3.0-or-later
//! The sync engine: claims jobs, runs them through their connector and
//! ingests what it fetches, idempotently.
//!
//! # Guarantees
//!
//! - One active job per connection, enforced by the store (a partial unique
//!   index), whatever the backend.
//! - A worker holds a lease renewed by a background task, so a long 2FA wait
//!   never loses it. Every write back carries a fencing token: a worker whose
//!   lease expired can neither renew nor finish the job.
//! - Only a job its owner started interactively may answer a challenge.
//!   Scheduled and MCP-triggered jobs run unattended; a connector that needs
//!   strong authentication returns [`ConnectorError::ScaRequired`] before
//!   sending anything, and the job waits for its owner
//!   ([`SyncJobStatus::NeedsUserAction`]).
//! - `Network` and `RateLimited` failures are retried with a bounded
//!   backoff; permanent failures end the job.
//! - Only the source the owner chose imports anything: a direct connection
//!   whose bank was switched to Enable Banking is never synced. A sync only
//!   records the direct connector's health; the source changes on a user
//!   request alone (ADR-0001).
//! - Every job state change, challenge and source notice is published on the
//!   [`EventBus`] for the connection owner only.
//! - A scheduled job may log in again with a password only under ADR-0005:
//!   the connector declares it, the owner opted in for that connection, and
//!   the job holds no re-login marker. The password comes from its own sealed
//!   blob (`relogin` domain), is submitted at most once per job behind a
//!   write-ahead marker, and any outcome but a recognised success erases it.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use chrono::Utc;
use solde_connector_sdk::browser::{BrowserClient, BrowserError};
use solde_connector_sdk::http::{HttpClient, HttpConfig, Url};
use solde_connector_sdk::{
    BankConnector, ChallengeResponse, Clock, ConnectorEnv, ConnectorError, ConnectorManifest,
    CredentialKind, CredentialSet, LoginContext, LoginOutcome, RedirectTarget, ReloginLedger,
    RequestSigner, RsaSigner, SecretString, SessionBlob, Stability, Tz, async_trait,
};
use solde_core_domain::{
    AccountId, Action, BankApplicationId, Connection, ConnectionId, Permission, SourceState,
    SyncJobStatus, SyncSourceKind, SyncTriggerKind, normalize_iban, permission_on,
};
use solde_secrets::{MasterKey, Sealed, Vault};
use solde_services::{
    AccountChanges, BankApplication, ClaimDisposition, ConnectionSecrets, ConnectionSourceState,
    NewAccount, NewAccountClaim, NewAccountSource, NewBankApplication, NewConnection, NewSyncJob,
    ReloginMarker, Store, StoreError, SyncJob, SyncJobLease, SyncJobOutcome, Timestamp,
};
use solde_sync_facade::{
    ActionReason, AspspInfo, ChallengeIntake, ChallengeView, ConnectionDirectory, ConnectorInfo,
    ConnectorStability, CredentialFieldInfo, CredentialFieldKind, CredentialInput,
    CredentialIntake, EnableBankingOffer as FacadeOffer, EventStream, FacadeError,
    FieldConstraintsInfo, InteractiveSync, NewApplicationInput, NewConnectionInput, Requester,
    SourceChoiceError, SourceKind, SourceStatus, SyncEvent, SyncEvents,
    SyncJobStatus as FacadeStatus, SyncJobView, SyncTrigger,
};
use zeroize::Zeroizing;

use crate::broker::{self, ChallengeRegistry};
use crate::credentials;
use crate::events::EventBus;
use crate::mapping;
use crate::source::{
    BankSource, DirectHealth, ENABLE_BANKING_CONNECTOR_ID, EnableBankingOffer, SourceNotice,
    SwitchError, SyncSource,
};

/// The vault row schema version, part of every seal's AAD.
const VAULT_SCHEMA: u32 = 1;
/// AAD domain for credentials (`cred_id, conn_id, schema`).
const CREDENTIALS_DOMAIN: &[u8] = b"credentials";
/// AAD domain for the saved bank session.
const SESSION_DOMAIN: &[u8] = b"session";
/// AAD domain for a shared bank application's credentials.
const APPLICATION_DOMAIN: &[u8] = b"application";
/// AAD domain for the re-login secret of ADR-0005 (identifier and password
/// only), so it can never be swapped with, or opened as, any other blob.
const RELOGIN_DOMAIN: &[u8] = b"relogin";
/// The longest a `RateLimited` delay is honoured before a retry.
const MAX_RATE_LIMIT_DELAY: Duration = Duration::from_secs(6 * 60 * 60);

/// How the engine runs, and how patient it is.
#[derive(Debug, Clone)]
pub struct SyncConfig {
    /// Opaque worker id, recorded on the job's lease.
    pub worker_id: String,
    /// How long one claim lasts; renewed by the heartbeat.
    pub lease: Duration,
    /// How often the heartbeat renews it, whatever the job is doing.
    pub heartbeat: Duration,
    /// Delays before each retry of a transient failure (so at most
    /// `retry_delays.len()` retries).
    pub retry_delays: Vec<Duration>,
    /// How many days of history a sync asks for on a first sync. Later syncs
    /// ask for the same window, which is safe: ingestion only removes rows
    /// inside the window it actually fetched.
    pub backfill_days: i64,
    /// How long a 2FA challenge waits for the owner's answer before the job
    /// goes to `needs_user_action` (the SDK's five minutes by default).
    pub challenge_timeout: Duration,
    /// The instance's public URL (`SOLDE_PUBLIC_URL`), used to build the
    /// consent callback. `None`: redirect-based consent is unavailable.
    pub public_url: Option<String>,
    /// How long a consent page may stay open. Longer than an SMS code: the
    /// owner leaves the app for the bank's site and comes back.
    pub redirect_timeout: Duration,
}

impl Default for SyncConfig {
    fn default() -> Self {
        Self {
            worker_id: format!("solde-{}", uuid::Uuid::now_v7()),
            lease: Duration::from_secs(30),
            heartbeat: Duration::from_secs(10),
            retry_delays: vec![
                Duration::from_secs(1),
                Duration::from_secs(4),
                Duration::from_secs(16),
            ],
            backfill_days: 14,
            challenge_timeout: LoginContext::DEFAULT_TIMEOUT,
            public_url: None,
            redirect_timeout: Duration::from_secs(15 * 60),
        }
    }
}

impl SyncConfig {
    /// The default configuration with a given worker id.
    pub fn with_worker(worker: impl Into<String>) -> Self {
        Self {
            worker_id: worker.into(),
            ..Self::default()
        }
    }
}

/// A connector ready to talk to one bank, with the clock it must use.
pub struct BuiltConnector {
    pub connector: Box<dyn BankConnector>,
    pub clock: Clock,
}

/// Builds one connector instance per connection.
pub trait ConnectorSource: Send + Sync {
    /// The connector for `connector_id`, or [`ConnectorError::Unsupported`]
    /// when it is not registered. `signer` is the connection's signing key,
    /// when its manifest declares one.
    fn build(
        &self,
        connector_id: &str,
        signer: Option<Arc<dyn RequestSigner>>,
    ) -> Result<BuiltConnector, ConnectorError>;

    /// The manifest of `connector_id`, when it is registered. Used to check
    /// submitted credentials before they are sealed, and to know which field
    /// holds a signing key, without building a connector or touching the
    /// network.
    fn manifest(&self, connector_id: &str) -> Option<ConnectorManifest>;

    /// Every registered connector's manifest, to offer them to users. None
    /// by default.
    fn manifests(&self) -> Vec<ConnectorManifest> {
        Vec::new()
    }
}

/// The live connectors of [`solde_connector_registry`].
pub struct RegistryConnectors {
    zone: Tz,
    /// The browser helper, when the app runs one: connectors whose bank login
    /// needs a real page cannot work without it.
    browser: Option<BrowserClient>,
}

impl RegistryConnectors {
    /// Live connectors, reading the bank's date in UTC.
    pub fn new() -> Self {
        Self {
            zone: Tz::UTC,
            browser: None,
        }
    }

    /// Live connectors, reading the bank's date in `zone`.
    pub fn with_timezone(zone: Tz) -> Self {
        Self {
            zone,
            browser: None,
        }
    }

    /// Hands every connector built here this browser helper.
    pub fn with_browser(mut self, browser: BrowserClient) -> Self {
        self.browser = Some(browser);
        self
    }

    /// Configures the helper from `SOLDE_BROWSER_HELPER_TOKEN` and
    /// `SOLDE_BROWSER_HELPER_PORT`, when a token is set. Without one, the app
    /// still starts: connectors that need a browser fail their login cleanly.
    pub fn with_browser_from_env(mut self) -> Self {
        match BrowserClient::from_env() {
            Ok(browser) => self.browser = Some(browser),
            Err(BrowserError::Unauthorized) => {}
            Err(error) => {
                tracing::warn!(%error, "cannot configure the browser helper");
            }
        }
        self
    }
}

impl Default for RegistryConnectors {
    fn default() -> Self {
        Self::new()
    }
}

impl ConnectorSource for RegistryConnectors {
    fn build(
        &self,
        connector_id: &str,
        signer: Option<Arc<dyn RequestSigner>>,
    ) -> Result<BuiltConnector, ConnectorError> {
        let entry =
            solde_connector_registry::by_id(connector_id).ok_or(ConnectorError::Unsupported)?;
        // The demo bank's dates are its fixtures' day, not today.
        let clock = solde_connector_registry::fixed_clock(connector_id)
            .unwrap_or_else(|| Clock::system(self.zone));
        let http = HttpClient::new(HttpConfig::live())?;
        let mut env = ConnectorEnv::new(http, clock).with_ws(
            solde_connector_sdk::ws::WsClient::new(solde_connector_sdk::ws::WsConfig::live())?,
        );
        if let Some(browser) = &self.browser {
            env = env.with_browser(browser.clone());
        }
        if let Some(signer) = signer {
            env = env.with_signer(signer);
        }
        let connector = (entry.build)(env)?;
        Ok(BuiltConnector { connector, clock })
    }

    fn manifest(&self, connector_id: &str) -> Option<ConnectorManifest> {
        solde_connector_registry::by_id(connector_id).map(|entry| entry.manifest)
    }

    fn manifests(&self) -> Vec<ConnectorManifest> {
        solde_connector_registry::entries()
            .into_iter()
            .map(|entry| entry.manifest)
            .collect()
    }
}

/// What went wrong running a job.
#[derive(Debug)]
pub enum SyncError {
    /// The store failed; safe to retry later.
    Store(StoreError),
    /// The connector failed: classified by the retry policy.
    Connector(ConnectorError),
    /// A sealed blob does not open: wrong key, or tampered data.
    Vault,
    /// The bank gave something the ledger cannot store.
    Invalid(&'static str),
    /// The connection or its job disappeared while the job ran.
    Gone,
    /// Another worker took the job over: this run was cancelled.
    LeaseLost,
    /// An unattended re-login's password submit went out, and no success
    /// was recorded for it (ADR-0005 § 3): the attempt is spent, the job
    /// ends without retry and the connection's re-login is switched off.
    ReloginUnconfirmed,
}

impl fmt::Display for SyncError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Store(_) => f.write_str("the store failed"),
            Self::Connector(err) => err.fmt(f),
            Self::Vault => f.write_str("a sealed blob could not be opened"),
            Self::Invalid(what) => write!(f, "the bank data does not map: {what}"),
            Self::Gone => f.write_str("the connection or job is gone"),
            Self::LeaseLost => f.write_str("another worker took the job over"),
            Self::ReloginUnconfirmed => {
                f.write_str("the unattended re-login was not confirmed by the bank")
            }
        }
    }
}

impl std::error::Error for SyncError {}

impl From<StoreError> for SyncError {
    fn from(err: StoreError) -> Self {
        Self::Store(err)
    }
}

fn chrono_duration(duration: Duration) -> chrono::Duration {
    chrono::Duration::from_std(duration).unwrap_or_else(|_| chrono::Duration::minutes(1))
}

fn facade_status(status: SyncJobStatus) -> FacadeStatus {
    match status {
        SyncJobStatus::Queued => FacadeStatus::Queued,
        SyncJobStatus::Running => FacadeStatus::Running,
        SyncJobStatus::NeedsUserAction => FacadeStatus::NeedsUserAction,
        SyncJobStatus::Succeeded => FacadeStatus::Succeeded,
        SyncJobStatus::Failed => FacadeStatus::Failed,
    }
}

fn view(job: &SyncJob) -> SyncJobView {
    SyncJobView {
        job_id: job.id.to_string(),
        connection: job.connection_id,
        status: facade_status(job.status),
    }
}

/// What the engine may do with one remote account it found.
enum Discovered {
    /// Transactions and balance may be written into this account.
    Active {
        account: AccountId,
        /// Whether the engine just created the account, so its owner grant is
        /// not in the access snapshot the run took before the loop.
        created: bool,
    },
    /// Nothing may be written: the source waits for the account's owner, or
    /// the claim was refused.
    Quarantined,
    /// The bank account cannot be mapped safely (several household accounts
    /// share its IBAN). Nothing is written, and the job goes on.
    Skipped(&'static str),
}

/// The sync engine of one process.
pub struct SyncEngine {
    store: Arc<dyn Store>,
    vault: Vault,
    connectors: Arc<dyn ConnectorSource>,
    challenges: Arc<ChallengeRegistry>,
    events: Arc<EventBus>,
    config: SyncConfig,
}

impl SyncEngine {
    /// Builds an engine holding the vault for this instance's master key.
    pub fn new(
        store: Arc<dyn Store>,
        master_key: &MasterKey,
        key_id: u32,
        connectors: Arc<dyn ConnectorSource>,
        config: SyncConfig,
    ) -> Self {
        let events = Arc::new(EventBus::new());
        Self {
            store,
            vault: Vault::new(master_key, key_id),
            connectors,
            challenges: Arc::new(ChallengeRegistry::with_events(
                Arc::clone(&events),
                config.challenge_timeout,
            )),
            events,
            config,
        }
    }

    /// The challenges waiting across connections.
    pub fn challenges(&self) -> Arc<ChallengeRegistry> {
        Arc::clone(&self.challenges)
    }

    /// The event bus every job, challenge and source notice is published on.
    pub fn events(&self) -> Arc<EventBus> {
        Arc::clone(&self.events)
    }

    pub fn config(&self) -> &SyncConfig {
        &self.config
    }

    // --- Unattended re-login (ADR-0005) ---------------------------------

    /// Turns unattended re-login on or off for one of `requester`'s
    /// connections.
    ///
    /// On: the connector must declare
    /// [`solde_connector_sdk::Capabilities::unattended_relogin`]
    /// ([`FacadeError::Invalid`] otherwise) and the connection must be its
    /// bank's active source ([`FacadeError::Conflict`] otherwise). The
    /// connection's credential is opened, its identifier and password (every
    /// field but a signing key) copied and sealed under the `relogin` domain.
    /// No sync runs: whether the bank trusts the device is checked at each
    /// scheduled run. Off: the secret is erased.
    ///
    /// The caller must only offer this to the owner in a browser session,
    /// never through an API token or MCP (ADR-0005 § 1.2). Another member
    /// gets [`FacadeError::NotFound`].
    pub async fn set_unattended_relogin(
        &self,
        requester: Requester,
        connection: ConnectionId,
        enabled: bool,
    ) -> Result<(), FacadeError> {
        let connection = self.owned(requester, connection).await?;
        let sealed = if enabled {
            let manifest = self
                .connectors
                .manifest(&connection.connector_id)
                .filter(|manifest| manifest.capabilities.unattended_relogin)
                .ok_or(FacadeError::Invalid)?;
            self.refuse_inactive(&connection).await?;
            let secrets = self
                .secrets(connection.id)
                .await
                .map_err(|_| FacadeError::Conflict)?;
            Some(
                self.seal_relogin(connection.id, &secrets.sealed_credentials, &manifest)
                    .map_err(|_| FacadeError::Conflict)?,
            )
        } else {
            None
        };
        let updated = self
            .store
            .set_connection_relogin(connection.id, sealed)
            .await
            .map_err(|_| FacadeError::Conflict)?;
        if !updated {
            return Err(FacadeError::NotFound);
        }
        tracing::info!(connection = %connection.id, enabled, "unattended re-login changed by the owner");
        Ok(())
    }

    /// Whether unattended re-login is on for one of `requester`'s
    /// connections. Only this flag ever leaves the engine, never the secret.
    pub async fn unattended_relogin_enabled(
        &self,
        requester: Requester,
        connection: ConnectionId,
    ) -> Result<bool, FacadeError> {
        let connection = self.owned(requester, connection).await?;
        let secrets = self
            .secrets(connection.id)
            .await
            .map_err(|_| FacadeError::NotFound)?;
        Ok(secrets.sealed_relogin.is_some())
    }

    /// Copies the identifier and password out of the sealed credential and
    /// seals them under the `relogin` domain. Signing keys are left out.
    fn seal_relogin(
        &self,
        connection: ConnectionId,
        sealed_credentials: &str,
        manifest: &ConnectorManifest,
    ) -> Result<String, SyncError> {
        let bytes = self.open(connection, CREDENTIALS_DOMAIN, sealed_credentials)?;
        let blob = std::str::from_utf8(&bytes).map_err(|_| SyncError::Invalid("credentials"))?;
        let mut fields = credentials::parse(blob).map_err(|_| SyncError::Invalid("credentials"))?;
        fields.retain(|name, _| {
            manifest
                .credential_fields
                .iter()
                .any(|field| field.name == name && field.kind != CredentialKind::SigningKey)
        });
        let relogin =
            credentials::to_blob(&fields).map_err(|_| SyncError::Invalid("credentials"))?;
        self.seal(connection, RELOGIN_DOMAIN, relogin.as_bytes())
    }

    // --- The run loop -------------------------------------------------

    /// One scheduler tick: turns due schedules into jobs, then claims and
    /// runs at most one due job. Returns the status the job ended with.
    pub async fn poll_once(&self, now: Timestamp) -> Result<Option<SyncJobStatus>, SyncError> {
        self.materialize_schedules(now).await?;
        let lease_until = now + chrono_duration(self.config.lease);
        let Some(lease) = self
            .store
            .claim_due_sync_job(&self.config.worker_id, now, lease_until)
            .await?
        else {
            return Ok(None);
        };
        Ok(Some(self.run_lease(lease).await?))
    }

    /// Records a job for every due schedule, then moves it to its next run.
    async fn materialize_schedules(&self, now: Timestamp) -> Result<(), SyncError> {
        while let Some(schedule) = self.store.due_sync_schedule(now).await? {
            if let Some(connection) = self.store.get_connection(schedule.connection_id).await?
                && !self.source_inactive(&connection).await?
            {
                let job = self
                    .store
                    .ensure_sync_job(NewSyncJob {
                        connection_id: connection.id,
                        household_id: connection.household_id,
                        requested_by: None,
                        trigger: SyncTriggerKind::Scheduled,
                    })
                    .await?;
                self.publish_job(&connection, &job);
            }
            let next = now + chrono::Duration::seconds(i64::from(schedule.interval_seconds));
            if !self
                .store
                .advance_sync_schedule(schedule.connection_id, next)
                .await?
            {
                break;
            }
        }
        Ok(())
    }

    /// Runs one claimed job, renewing its lease meanwhile.
    async fn run_lease(&self, lease: SyncJobLease) -> Result<SyncJobStatus, SyncError> {
        // Read once for the events and the source bookkeeping; a connection
        // deleted meanwhile has nobody left to tell.
        let connection = self.store.get_connection(lease.job.connection_id).await?;
        if let Some(connection) = &connection {
            self.publish_job(connection, &lease.job);
        }
        let lost = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(tokio::sync::Notify::new());
        let heartbeat = self.spawn_heartbeat(lease.clone(), Arc::clone(&lost), Arc::clone(&stop));
        // Cancelling the run the moment the lease is lost closes the window
        // in which a stale worker could still write: dropping the future
        // aborts its store transaction, and every later write is skipped.
        let result = tokio::select! {
            () = stop.notified() => Err(SyncError::LeaseLost),
            result = self.sync(&lease) => result,
        };
        heartbeat.abort();
        if lost.load(Ordering::SeqCst) {
            // Another worker owns the job now: touch nothing.
            tracing::warn!(job = %lease.job.id, "lease lost, leaving the job alone");
            return Ok(lease.job.status);
        }
        let now = Utc::now();
        let outcome = self.outcome(&result, lease.job.attempts, now);
        if !self.store.finish_sync_job(&lease, outcome, now).await? {
            // The fencing token moved: another worker took over.
            return Ok(lease.job.status);
        }
        let status = match outcome {
            SyncJobOutcome::Succeeded => SyncJobStatus::Succeeded,
            SyncJobOutcome::Failed => SyncJobStatus::Failed,
            SyncJobOutcome::NeedsUserAction => SyncJobStatus::NeedsUserAction,
            SyncJobOutcome::Retry { .. } => SyncJobStatus::Queued,
        };
        // A permanent failure is otherwise silent: record why, without any
        // credential, account data or bank label.
        if status == SyncJobStatus::Failed
            && let Err(err) = &result
        {
            tracing::warn!(job = %lease.job.id, error = %err, "sync failed");
        }
        if let Some(connection) = &connection {
            let finished = SyncJob {
                status,
                ..lease.job.clone()
            };
            self.publish_job(connection, &finished);
            if status == SyncJobStatus::NeedsUserAction {
                self.events.publish(
                    owner_of(connection),
                    SyncEvent::NeedsUserAction {
                        connection: connection.id,
                        job_id: finished.id.to_string(),
                        reason: action_reason(&result),
                    },
                );
            }
            // Health bookkeeping must never turn a finished job into an
            // error: log a failure and move on.
            if let Err(err) = self.record_source_outcome(connection, &result).await {
                tracing::warn!(error = %err, "cannot record the direct connector's health");
            }
        }
        Ok(status)
    }

    /// Publishes a job's current state for its connection owner.
    fn publish_job(&self, connection: &Connection, job: &SyncJob) {
        self.events
            .publish(owner_of(connection), SyncEvent::Job(view(job)));
    }

    /// Whether `connection` is a direct connection whose bank the owner
    /// switched to Enable Banking: then it imports nothing (ADR-0001).
    async fn source_inactive(&self, connection: &Connection) -> Result<bool, StoreError> {
        if connection.connector_id == ENABLE_BANKING_CONNECTOR_ID {
            return Ok(false);
        }
        Ok(self
            .store
            .connection_source_state(connection.id)
            .await?
            .is_some_and(|state| state.source == SyncSourceKind::EnableBanking))
    }

    /// Whether the connection's owner has an Enable Banking connection.
    async fn has_enable_banking(&self, connection: &Connection) -> Result<bool, StoreError> {
        Ok(self
            .store
            .list_connections(connection.household_id)
            .await?
            .iter()
            .any(|other| {
                other.owner_user_id == connection.owner_user_id
                    && other.connector_id == ENABLE_BANKING_CONNECTOR_ID
            }))
    }

    /// The source state machine of a direct connection, as stored.
    async fn bank_source(
        &self,
        connection: &Connection,
        state: &ConnectionSourceState,
    ) -> Result<BankSource, StoreError> {
        let active = match state.source {
            SyncSourceKind::Direct => SyncSource::Direct,
            SyncSourceKind::EnableBanking => SyncSource::EnableBanking,
        };
        let direct = match state.direct_broken_since {
            Some(since) => DirectHealth::Broken {
                since: since.date_naive(),
            },
            None => DirectHealth::Healthy,
        };
        Ok(BankSource::restore(
            active,
            direct,
            self.has_enable_banking(connection).await?,
        ))
    }

    /// Feeds a direct connection's sync outcome to the source rules: a
    /// `Broken` connector is marked broken (one proposal per breakage), a
    /// success marks it healthy again. Never changes the active source.
    async fn record_source_outcome(
        &self,
        connection: &Connection,
        result: &Result<(), SyncError>,
    ) -> Result<(), StoreError> {
        if connection.connector_id == ENABLE_BANKING_CONNECTOR_ID {
            return Ok(());
        }
        let outcome = match result {
            Ok(()) => Ok(()),
            Err(SyncError::Connector(err)) => Err(err),
            // Not the connector's doing: says nothing about its health.
            Err(_) => return Ok(()),
        };
        let Some(state) = self.store.connection_source_state(connection.id).await? else {
            return Ok(());
        };
        let mut bank = self.bank_source(connection, &state).await?;
        let before = bank.direct_health();
        let now = Utc::now();
        let notice = bank.record_outcome(SyncSource::Direct, now.date_naive(), outcome);
        if bank.direct_health() != before {
            let since = match bank.direct_health() {
                DirectHealth::Broken { .. } => Some(now),
                DirectHealth::Healthy => None,
            };
            self.store
                .set_direct_broken_since(connection.id, since)
                .await?;
        }
        let owner = owner_of(connection);
        match notice {
            Some(SourceNotice::DirectConnectorBroken { .. }) => {
                if let Some(proposal) = bank.proposal() {
                    self.events.publish(
                        owner,
                        SyncEvent::SourceProposal {
                            connection: connection.id,
                            offer: facade_offer(proposal.offer),
                        },
                    );
                }
            }
            Some(SourceNotice::DirectConnectorRecovered) => self.events.publish(
                owner,
                SyncEvent::SourceRecovered {
                    connection: connection.id,
                },
            ),
            None => {}
        }
        Ok(())
    }

    /// Renews the lease until it is lost or the job is over.
    fn spawn_heartbeat(
        &self,
        lease: SyncJobLease,
        lost: Arc<AtomicBool>,
        stop: Arc<tokio::sync::Notify>,
    ) -> tokio::task::JoinHandle<()> {
        let store = Arc::clone(&self.store);
        let interval = self.config.heartbeat;
        let lease_for = chrono_duration(self.config.lease);
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(interval);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                ticker.tick().await;
                let until = Utc::now() + lease_for;
                match store.renew_sync_job_lease(&lease, until).await {
                    Ok(true) => {}
                    Ok(false) => {
                        lost.store(true, Ordering::SeqCst);
                        stop.notify_one();
                        return;
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "cannot renew the job lease");
                        lost.store(true, Ordering::SeqCst);
                        stop.notify_one();
                        return;
                    }
                }
            }
        })
    }

    /// The whole run of one job.
    async fn sync(&self, lease: &SyncJobLease) -> Result<(), SyncError> {
        let connection = self.connection(lease.job.connection_id).await?;
        // A run killed outright (aborted, process stopped) never reaches the
        // cleanup after `login`: this guard still forgets its consent
        // registrations when the future is dropped.
        let _redirects = ClearRedirectsOnDrop {
            challenges: &self.challenges,
            connection: connection.id,
        };
        if self.source_inactive(&connection).await? {
            // Queued before the owner switched the bank to Enable Banking:
            // only the active source imports, so this one does nothing.
            tracing::debug!(connection = %connection.id, "inactive source, nothing synced");
            return Ok(());
        }
        let secrets = self.secrets(connection.id).await?;
        let declared = self.connectors.manifest(&connection.connector_id);
        // A signing key (not a credential) is opened for every sync,
        // unattended ones included: it only signs requests.
        let signer = match &declared {
            Some(manifest) => self.open_signer(connection.id, &secrets, manifest)?,
            None => None,
        };
        let built = self
            .connectors
            .build(&connection.connector_id, signer)
            .map_err(SyncError::Connector)?;
        let manifest = built.connector.manifest();
        let previous = self.open_session(connection.id, &secrets)?;

        let interactive = self.may_interact(lease, &connection);
        let interaction = self.challenges.for_connection(
            connection.id,
            owner_of(&connection),
            self.config.redirect_timeout,
        );
        // The re-login password of ADR-0005, when every condition holds.
        let relogin = if interactive {
            None
        } else {
            self.relogin_credentials(lease, &connection, &secrets, declared.as_ref())
                .await?
        };
        let ledger = JobLedger::new(&*self.store, lease);
        let context = if interactive {
            // Filter with the manifest the signer was opened from, so the two
            // checks can never disagree.
            let credentials = self.open_credentials(
                connection.id,
                &secrets.sealed_credentials,
                declared.as_ref().unwrap_or(&manifest),
            )?;
            // The context bounds the longest wait (a consent page); each
            // challenge then waits its own kind's timeout in the registry.
            let mut context = LoginContext::interactive(&interaction, credentials).with_timeout(
                self.config
                    .challenge_timeout
                    .max(self.config.redirect_timeout),
            );
            // A consent page needs a callback the bank can reach. Without a
            // public URL, the connector sees no target and must use another
            // way (or answer `ScaRequired`).
            if let Some(target) = self.consent_target(&connection, &manifest)? {
                context = context.with_redirect_target(target);
            }
            context
        } else if let Some(credentials) = relogin {
            tracing::info!(
                connection = %connection.id,
                "scheduled sync: unattended re-login allowed for this job"
            );
            LoginContext::unattended_relogin(credentials, &ledger)
        } else {
            LoginContext::unattended()
        };

        let login = built
            .connector
            .login(&context, previous)
            .await
            .map_err(SyncError::Connector);
        // The job is done with its consent redirect: a late callback must not
        // find it any more.
        self.challenges.clear_redirects(connection.id);
        let login = if context.is_relogin() {
            self.settle_relogin(connection.id, &context, &ledger, login)
                .await
        } else {
            login
        };
        drop(context);
        let LoginOutcome {
            session,
            valid_until,
        } = login?;
        // Record the announced consent expiry (best-effort). In the nominal
        // path the session is saved first, so a storage failure never loses a
        // login the owner just completed. When the bank says the consent is
        // already over, the date is recorded before the early return, so the
        // "re-authorise" state still knows when it ended.
        if let Some(expires) = valid_until
            && expires <= built.clock.now()
        {
            tracing::info!(
                connection = %connection.id,
                expires = %expires,
                "the bank says the consent is over; stopping before any data call"
            );
            self.record_consent_expiry(connection.id, valid_until).await;
            return Err(SyncError::Connector(ConnectorError::SessionExpired));
        }
        // Persist the session at once: the next unattended run reuses it
        // without any credential and without any 2FA.
        let sealed = self.seal(connection.id, SESSION_DOMAIN, session.expose())?;
        self.store
            .set_connection_session(connection.id, Some(sealed))
            .await?;
        // Only now that the session is safe: a date, not a secret.
        self.record_consent_expiry(connection.id, valid_until).await;

        let accounts = built
            .connector
            .accounts(&session)
            .await
            .map_err(SyncError::Connector)?;
        let complete_through = mapping::date(built.clock.last_complete_day())
            .map_err(|_| SyncError::Invalid("date"))?;
        let since =
            built.clock.last_complete_day() - chrono::Duration::days(self.config.backfill_days);
        let covered_from = mapping::date(since).map_err(|_| SyncError::Invalid("date"))?;

        // Access as it stood when the job started: a created account always
        // belongs to the connection owner (its grant is new), every other one
        // is checked against this snapshot.
        let accesses = self
            .store
            .list_household_access(connection.household_id)
            .await?;
        for remote in accounts {
            let (account_id, created) = match self.account_for(&connection, &remote).await? {
                Discovered::Quarantined => {
                    // The remote id is the bank's own account identifier,
                    // which can be an account number: never log it.
                    tracing::debug!(
                        connection = %connection.id,
                        "account quarantined until its owner decides; nothing written"
                    );
                    continue;
                }
                Discovered::Skipped(reason) => {
                    tracing::warn!(
                        connection = %connection.id,
                        reason,
                        "account skipped; nothing written"
                    );
                    continue;
                }
                Discovered::Active { account, created } => (account, created),
            };
            let permission = if created {
                Some(Permission::Owner)
            } else {
                permission_on(&accesses, connection.owner_user_id, account_id)
            };
            let Some(permission) = permission else {
                // The owner's access was revoked since the source was
                // created: never write into an account they can no longer
                // see.
                tracing::warn!(
                    connection = %connection.id,
                    "the connection owner can no longer see this account; nothing written"
                );
                continue;
            };
            if manifest.capabilities.transactions {
                let rows = built
                    .connector
                    .transactions(&session, &remote.remote_id, since)
                    .await
                    .map_err(SyncError::Connector)?;
                let incoming = rows
                    .into_iter()
                    .map(mapping::transaction)
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|_| SyncError::Invalid("transaction"))?;
                self.store
                    .ingest_transactions(
                        connection.id,
                        account_id,
                        incoming,
                        covered_from,
                        complete_through,
                        Utc::now(),
                    )
                    .await?;
            }
            // A snapshot of the holdings and their latest prices, for accounts
            // that have them. Neither is a ledger: the account balance and its
            // transactions stay the source of truth.
            let mut valuation: Option<i64> = None;
            let mut holdings_fetched = false;
            if matches!(
                remote.kind,
                solde_connector_sdk::AccountKind::Investment
                    | solde_connector_sdk::AccountKind::LifeInsurance
            ) {
                let mut holdings = Vec::new();
                if manifest.capabilities.positions {
                    let rows = built
                        .connector
                        .positions(&session, &remote.remote_id)
                        .await
                        .map_err(SyncError::Connector)?;
                    holdings = rows.clone();
                    holdings_fetched = true;
                    let incoming = rows
                        .into_iter()
                        .map(mapping::position)
                        .collect::<Result<Vec<_>, _>>()
                        .map_err(|_| SyncError::Invalid("position"))?;
                    self.store
                        .replace_positions(account_id, incoming, Utc::now())
                        .await?;
                }
                let mut quotes = Vec::new();
                if manifest.capabilities.quotes {
                    match built.connector.quotes(&session, &remote.remote_id).await {
                        Ok(rows) => {
                            quotes = rows.clone();
                            let incoming = rows
                                .into_iter()
                                .map(mapping::quote)
                                .collect::<Result<Vec<_>, _>>()
                                .map_err(|_| SyncError::Invalid("quote"))?;
                            self.store
                                .upsert_quotes(account_id, incoming, Utc::now())
                                .await?;
                        }
                        Err(error) => {
                            // Prices only refine the valuation: the holdings'
                            // own price or cost still values the account. Never
                            // fail the sync, and never wipe the stored prices
                            // on a failed fetch.
                            tracing::warn!(
                                connection = %connection.id,
                                error = %error,
                                "quotes fetch failed; keeping the last prices"
                            );
                        }
                    }
                }
                // What the holdings are worth now, else what they cost: a
                // bank that gives no per-account balance still has a value.
                // Only in the account's own currency: no conversion exists,
                // and a wrong number is worse than an unknown one.
                valuation = portfolio_value_minor(&holdings, &quotes, remote.currency);
            }
            // Setting the opening balance edits the account, which a shared
            // read-only account does not allow: transactions alone are
            // ingested then.
            let balance = remote
                .balance_minor
                .or(valuation)
                .filter(|_| permission.allows(Action::Edit));
            match balance {
                Some(balance) => {
                    self.align_opening_balance(&connection, account_id, balance)
                        .await?;
                }
                // The holdings were fetched and nothing could be valued (sold
                // out, a holding without a price, another currency): the
                // balance is unknown, never the previous sync's valuation.
                None if holdings_fetched && permission.allows(Action::Edit) => {
                    self.clear_opening_balance(&connection, account_id).await?;
                }
                None => {}
            }
        }
        Ok(())
    }

    /// Records the expiry a connector announced, best-effort.
    ///
    /// The column only feeds the renewal notices. Losing a write must never
    /// undo a sync whose session was just saved: a consent obtained through a
    /// redirect cannot be replayed (its single-use state is gone). A connector
    /// that announces nothing leaves the last known date alone; the next
    /// successful login re-announces it.
    async fn record_consent_expiry(
        &self,
        connection: ConnectionId,
        valid_until: Option<Timestamp>,
    ) {
        let Some(expires) = valid_until else {
            return;
        };
        match self
            .store
            .set_connection_consent_expiry(connection, Some(expires))
            .await
        {
            Ok(true) => {}
            Ok(false) => tracing::debug!(
                connection = %connection,
                "the connection is gone; its consent expiry was not recorded"
            ),
            Err(error) => tracing::warn!(
                connection = %connection,
                error = %error,
                "cannot record the consent expiry"
            ),
        }
    }

    /// The re-login credentials for this job, when ADR-0005 allows one:
    /// a scheduled job, a connector that declares the capability, an owner
    /// who opted in on this connection, and no marker on the job yet.
    ///
    /// A job that already sent its password without a recorded success (a
    /// run aborted, a lease lost, a restart) fails closed: the attempt is
    /// spent, so the re-login is switched off and the job ends.
    async fn relogin_credentials(
        &self,
        lease: &SyncJobLease,
        connection: &Connection,
        secrets: &ConnectionSecrets,
        manifest: Option<&ConnectorManifest>,
    ) -> Result<Option<CredentialSet>, SyncError> {
        // MCP and API-token syncs never use the password (ADR-0005 § 1.5).
        if lease.job.trigger != SyncTriggerKind::Scheduled {
            return Ok(None);
        }
        match lease.job.relogin {
            None => {}
            // The accepted submit opened the session this job reuses.
            Some(ReloginMarker::Accepted) => return Ok(None),
            Some(ReloginMarker::Sent) => {
                self.erase_relogin(
                    connection.id,
                    "a reclaimed job found its password submit unconfirmed",
                )
                .await;
                return Err(SyncError::ReloginUnconfirmed);
            }
        }
        let Some(manifest) = manifest.filter(|m| m.capabilities.unattended_relogin) else {
            return Ok(None);
        };
        let Some(sealed) = &secrets.sealed_relogin else {
            return Ok(None);
        };
        self.open_relogin(connection.id, sealed, manifest).map(Some)
    }

    /// Applies ADR-0005 § 3 to the end of a re-login: a submit without a
    /// recorded success spends the attempt, switches re-login off and ends
    /// the job without retry, unless the bank refused the password
    /// (`AuthFailed`) or asked for a second factor (`ScaRequired`), which keep
    /// their own outcome. A marker that could not be committed before the
    /// submit means nothing was sent: the store error is retried as usual.
    async fn settle_relogin(
        &self,
        connection: ConnectionId,
        context: &LoginContext<'_>,
        ledger: &JobLedger<'_>,
        login: Result<LoginOutcome, SyncError>,
    ) -> Result<LoginOutcome, SyncError> {
        let failure = ledger.take_failure();
        if !context.relogin_password_sent() {
            // Nothing was sent: no attempt spent.
            return match failure {
                Some(err) => Err(err),
                None => login,
            };
        }
        if context.relogin_accepted() {
            return login;
        }
        self.erase_relogin(connection, "the password submit was not confirmed")
            .await;
        match login {
            Err(SyncError::Connector(
                err @ (ConnectorError::ScaRequired | ConnectorError::AuthFailed),
            )) if failure.is_none() => Err(SyncError::Connector(err)),
            _ => Err(SyncError::ReloginUnconfirmed),
        }
    }

    /// Switches the connection's re-login off by erasing its secret,
    /// best-effort: a failure is logged (never the secret).
    async fn erase_relogin(&self, connection: ConnectionId, why: &'static str) {
        match self.store.set_connection_relogin(connection, None).await {
            Ok(_) => tracing::warn!(
                connection = %connection,
                reason = why,
                "unattended re-login switched off"
            ),
            Err(error) => tracing::warn!(
                connection = %connection,
                reason = why,
                error = %error,
                "cannot switch the unattended re-login off"
            ),
        }
    }

    /// Whether this job may surface a 2FA challenge: only an interactive
    /// job the connection owner started.
    fn may_interact(&self, lease: &SyncJobLease, connection: &Connection) -> bool {
        may_interact(lease, connection)
    }

    /// The redirect target for one interactive job, when the instance has a
    /// public URL: a fresh single-use `state`, remembered in the broker so the
    /// bank's callback can answer the challenge the connector raises.
    fn consent_target(
        &self,
        connection: &Connection,
        manifest: &ConnectorManifest,
    ) -> Result<Option<RedirectTarget>, SyncError> {
        let Some(url) = consent_callback_url(&self.config, manifest.id) else {
            tracing::debug!(
                connection = %connection.id,
                "no public URL: consent redirects are unavailable"
            );
            return Ok(None);
        };
        // Two v7 UUIDs: a single-use value no one can guess.
        let state = SecretString::new(format!(
            "{}{}",
            uuid::Uuid::now_v7().simple(),
            uuid::Uuid::now_v7().simple()
        ));
        self.challenges.register_redirect(
            solde_services::hash_token(state.expose()),
            connection.id,
            manifest.id,
            url.clone(),
            self.config.redirect_timeout,
        );
        Ok(Some(RedirectTarget::new(url, state)))
    }

    /// The local account a remote one feeds, creating it (and its source) on
    /// first sight, or recording a claim when its IBAN is another member's
    /// private account.
    ///
    /// Order matters:
    ///
    /// 1. an existing source decides (active feeds the account, pending
    ///    writes nothing);
    /// 2. no household account carries the IBAN: a new account is created;
    /// 3. exactly one carries it and the connection owner can see it: this
    ///    connection feeds the same account, non-authoritative;
    /// 4. exactly one carries it and the owner cannot see it: a claim is
    ///    recorded atomically with a quarantined source;
    /// 5. several carry it: ambiguous, so the account is skipped (the job
    ///    goes on) instead of guessing or revealing a hidden one.
    async fn account_for(
        &self,
        connection: &Connection,
        remote: &solde_connector_sdk::RemoteAccount,
    ) -> Result<Discovered, SyncError> {
        let remote_key = remote.remote_id.as_str().to_owned();
        if let Some(source) = self
            .store
            .connection_source(connection.id, &remote_key)
            .await?
        {
            return Ok(match source.state {
                SourceState::Active => Discovered::Active {
                    account: source.account_id,
                    created: false,
                },
                SourceState::PendingClaim => Discovered::Quarantined,
            });
        }
        let Some(iban) = remote
            .iban
            .as_deref()
            .map(normalize_iban)
            .filter(|iban| !iban.is_empty())
        else {
            return self.link_identity(connection, remote, &remote_key).await;
        };

        let matches = self
            .store
            .accounts_with_iban(connection.household_id, &iban)
            .await?;
        let [target] = matches.as_slice() else {
            return match matches.len() {
                0 => self.link_identity(connection, remote, &remote_key).await,
                _ => Ok(Discovered::Skipped("ambiguous IBAN")),
            };
        };

        let accesses = self
            .store
            .list_household_access(connection.household_id)
            .await?;
        if permission_on(&accesses, connection.owner_user_id, *target).is_some() {
            // Already shared (or owned): this connection feeds the same
            // account, without taking authority from its current source.
            // This connection's source still feeds the same account; the
            // identity may belong to another connection of the same login.
            let _ = self
                .store
                .bind_account_identity(
                    connection.household_id,
                    connection.owner_user_id,
                    &connection.connector_id,
                    &remote_key,
                    *target,
                )
                .await?;
            let authoritative = self.store.list_account_sources(*target).await?.is_empty();
            self.store
                .upsert_account_source(NewAccountSource {
                    account_id: *target,
                    connection_id: connection.id,
                    remote_account_id: remote_key,
                    authoritative,
                    state: SourceState::Active,
                })
                .await?;
            return Ok(Discovered::Active {
                account: *target,
                created: false,
            });
        }

        // One private account: record the claim and this connection's
        // quarantined source in one transaction, so an acceptance that races
        // with this sync can never be undone.
        let disposition = self
            .store
            .record_account_claim(
                NewAccountClaim {
                    household_id: connection.household_id,
                    iban,
                    requester_user_id: connection.owner_user_id,
                    target_account_id: Some(*target),
                },
                connection.id,
                &remote_key,
                Utc::now(),
            )
            .await?;
        Ok(match disposition {
            ClaimDisposition::Active => Discovered::Active {
                account: *target,
                created: false,
            },
            ClaimDisposition::Pending | ClaimDisposition::Refused => Discovered::Quarantined,
        })
    }

    /// Reuses the account a previous connection of the same bank already
    /// linked to this bank account id, or creates one.
    ///
    /// A removed connection takes its sources with it, so the remote id would
    /// otherwise be lost and reconnecting would duplicate every account.
    async fn link_identity(
        &self,
        connection: &Connection,
        remote: &solde_connector_sdk::RemoteAccount,
        remote_key: &str,
    ) -> Result<Discovered, SyncError> {
        let Some(account) = self
            .store
            .account_by_identity(
                connection.household_id,
                connection.owner_user_id,
                &connection.connector_id,
                remote_key,
            )
            .await?
        else {
            return self.create_account(connection, remote, remote_key).await;
        };
        let accesses = self
            .store
            .list_household_access(connection.household_id)
            .await?;
        if permission_on(&accesses, connection.owner_user_id, account).is_none() {
            // The link survives the connection; access does not. Never write
            // into an account its owner can no longer see.
            tracing::warn!(
                connection = %connection.id,
                "the owner can no longer see the account this bank account was linked to; nothing written"
            );
            return Ok(Discovered::Skipped("known account not visible"));
        }
        let authoritative = self.store.list_account_sources(account).await?.is_empty();
        self.store
            .upsert_account_source(NewAccountSource {
                account_id: account,
                connection_id: connection.id,
                remote_account_id: remote_key.to_owned(),
                authoritative,
                state: SourceState::Active,
            })
            .await?;
        Ok(Discovered::Active {
            account,
            created: false,
        })
    }

    /// Creates a new account for a remote one and its authoritative source.
    async fn create_account(
        &self,
        connection: &Connection,
        remote: &solde_connector_sdk::RemoteAccount,
        remote_key: &str,
    ) -> Result<Discovered, SyncError> {
        let currency = mapping::currency(remote.currency)
            .map_err(|_| SyncError::Invalid("account currency"))?;
        let account = self
            .store
            .create_account(
                NewAccount {
                    household_id: connection.household_id,
                    kind: mapping::account_kind(remote.kind),
                    name: remote.name.clone(),
                    iban: remote.iban.clone(),
                    currency,
                    balance_minor: None,
                },
                connection.owner_user_id,
            )
            .await?;
        let bound = self
            .store
            .bind_account_identity(
                connection.household_id,
                connection.owner_user_id,
                &connection.connector_id,
                remote_key,
                account.id,
            )
            .await?;
        if bound != account.id {
            // Another connection created this bank account first: drop the
            // empty twin and feed the account that won.
            self.store
                .delete_account(connection.owner_user_id, account.id)
                .await?;
            let authoritative = self.store.list_account_sources(bound).await?.is_empty();
            self.store
                .upsert_account_source(NewAccountSource {
                    account_id: bound,
                    connection_id: connection.id,
                    remote_account_id: remote_key.to_owned(),
                    authoritative,
                    state: SourceState::Active,
                })
                .await?;
            return Ok(Discovered::Active {
                account: bound,
                created: false,
            });
        }
        self.store
            .upsert_account_source(NewAccountSource {
                account_id: account.id,
                connection_id: connection.id,
                remote_account_id: remote_key.to_owned(),
                authoritative: true,
                state: SourceState::Active,
            })
            .await?;
        Ok(Discovered::Active {
            account: account.id,
            created: true,
        })
    }

    /// Stores the bank's current balance as the account's opening balance.
    ///
    /// `accounts.balance_minor` is the *opening* balance and
    /// `services::current_balance` adds every booked transaction to it. The
    /// bank's balance already includes the booked rows the sync ingests, so
    /// the opening balance is `bank balance - booked total` (in the account
    /// currency). Recomputing it on every sync is stable: the bank balance
    /// grows with the booked rows, so the difference does not move, while a
    /// brand-new account gets the right starting point.
    async fn align_opening_balance(
        &self,
        connection: &Connection,
        account: solde_core_domain::AccountId,
        bank_balance_minor: i64,
    ) -> Result<(), SyncError> {
        let totals = self.store.booked_totals(connection.household_id).await?;
        let booked = totals.get(&account).copied().unwrap_or(0);
        let opening = i128::from(bank_balance_minor) - booked;
        let opening = i64::try_from(opening).map_err(|_| SyncError::Invalid("opening balance"))?;
        self.store
            .update_account(
                connection.owner_user_id,
                account,
                AccountChanges {
                    name: None,
                    balance_minor: Some(Some(opening)),
                },
            )
            .await?;
        Ok(())
    }

    /// Forgets a valuation the last sync stored.
    ///
    /// The holdings were fetched and none could be valued: an emptied
    /// portfolio, a holding without a market value, price or cost, or a
    /// position in another currency. The balance is then unknown; keeping the
    /// previous sync's number would show a valuation that no longer exists.
    async fn clear_opening_balance(
        &self,
        connection: &Connection,
        account: solde_core_domain::AccountId,
    ) -> Result<(), SyncError> {
        self.store
            .update_account(
                connection.owner_user_id,
                account,
                AccountChanges {
                    name: None,
                    balance_minor: Some(None),
                },
            )
            .await?;
        Ok(())
    }

    // --- Errors and retries -------------------------------------------

    /// How a run ends, as the store records it.
    fn outcome(
        &self,
        result: &Result<(), SyncError>,
        attempts: u32,
        now: Timestamp,
    ) -> SyncJobOutcome {
        outcome(&self.config, result, attempts, now)
    }

    // --- Sealing ------------------------------------------------------

    fn seal(
        &self,
        connection: ConnectionId,
        domain: &[u8],
        plaintext: &[u8],
    ) -> Result<String, SyncError> {
        let sealed = self
            .vault
            .seal(
                connection.to_string().as_bytes(),
                domain,
                VAULT_SCHEMA,
                plaintext,
            )
            .map_err(|_| SyncError::Vault)?;
        serde_json::to_string(&sealed).map_err(|_| SyncError::Vault)
    }

    fn open(
        &self,
        connection: ConnectionId,
        domain: &[u8],
        sealed: &str,
    ) -> Result<Zeroizing<Vec<u8>>, SyncError> {
        let parsed: Sealed = serde_json::from_str(sealed).map_err(|_| SyncError::Vault)?;
        self.vault
            .unseal(
                &parsed,
                connection.to_string().as_bytes(),
                domain,
                VAULT_SCHEMA,
            )
            .map_err(|_| SyncError::Vault)
    }

    fn open_session(
        &self,
        connection: ConnectionId,
        secrets: &ConnectionSecrets,
    ) -> Result<Option<SessionBlob>, SyncError> {
        match &secrets.sealed_session {
            Some(sealed) => {
                let bytes = self.open(connection, SESSION_DOMAIN, sealed)?;
                Ok(Some(SessionBlob::new(bytes.to_vec())))
            }
            None => Ok(None),
        }
    }

    fn seal_application(
        &self,
        application: BankApplicationId,
        plaintext: &[u8],
    ) -> Result<String, SyncError> {
        let sealed = self
            .vault
            .seal(
                application.to_string().as_bytes(),
                APPLICATION_DOMAIN,
                VAULT_SCHEMA,
                plaintext,
            )
            .map_err(|_| SyncError::Vault)?;
        serde_json::to_string(&sealed).map_err(|_| SyncError::Vault)
    }

    fn open_application(
        &self,
        application: BankApplicationId,
        sealed: &str,
    ) -> Result<Zeroizing<Vec<u8>>, SyncError> {
        let parsed: Sealed = serde_json::from_str(sealed).map_err(|_| SyncError::Vault)?;
        self.vault
            .unseal(
                &parsed,
                application.to_string().as_bytes(),
                APPLICATION_DOMAIN,
                VAULT_SCHEMA,
            )
            .map_err(|_| SyncError::Vault)
    }

    fn open_credentials(
        &self,
        connection: ConnectionId,
        sealed: &str,
        manifest: &ConnectorManifest,
    ) -> Result<CredentialSet, SyncError> {
        let bytes = self.open(connection, CREDENTIALS_DOMAIN, sealed)?;
        let blob = std::str::from_utf8(&bytes).map_err(|_| SyncError::Invalid("credentials"))?;
        let fields = credentials::parse(blob).map_err(|_| SyncError::Invalid("credentials"))?;
        // Signing keys are not credentials: they never reach the connector as
        // text, even in an interactive run.
        Ok(credentials::into_set(fields, manifest))
    }

    /// The re-login secret, opened on its own path and domain: an unattended
    /// run never opens `credentials` to log in.
    fn open_relogin(
        &self,
        connection: ConnectionId,
        sealed: &str,
        manifest: &ConnectorManifest,
    ) -> Result<CredentialSet, SyncError> {
        let bytes = self.open(connection, RELOGIN_DOMAIN, sealed)?;
        let blob = std::str::from_utf8(&bytes).map_err(|_| SyncError::Invalid("relogin"))?;
        let fields = credentials::parse(blob).map_err(|_| SyncError::Invalid("relogin"))?;
        Ok(credentials::into_set(fields, manifest))
    }

    /// The signing key of a connection whose manifest declares one, or `None`
    /// for every other connector.
    ///
    /// The key is a field of the sealed credentials, but it never reaches a
    /// [`CredentialSet`]: it becomes a [`RequestSigner`], which can only sign
    /// bytes. Unlike a password, it is opened for unattended syncs too.
    fn open_signer(
        &self,
        connection: ConnectionId,
        secrets: &ConnectionSecrets,
        manifest: &ConnectorManifest,
    ) -> Result<Option<Arc<dyn RequestSigner>>, SyncError> {
        let Some(field) = manifest
            .credential_fields
            .iter()
            .find(|field| field.kind == CredentialKind::SigningKey)
        else {
            return Ok(None);
        };
        let bytes = self.open(connection, CREDENTIALS_DOMAIN, &secrets.sealed_credentials)?;
        let blob = std::str::from_utf8(&bytes).map_err(|_| SyncError::Invalid("credentials"))?;
        let fields = credentials::parse(blob).map_err(|_| SyncError::Invalid("credentials"))?;
        // Absent is not broken: a connector that declares the key optional works
        // without it (`ConnectorEnv::signer()` is `None`), and intake already
        // drops a blank optional value before sealing.
        let Some(pem) = fields.get(field.name) else {
            return if field.required {
                Err(SyncError::Invalid("signing key"))
            } else {
                Ok(None)
            };
        };
        let signer =
            RsaSigner::from_pkcs8_pem(pem).map_err(|_| SyncError::Invalid("signing key"))?;
        Ok(Some(Arc::new(signer)))
    }

    // --- Ownership ----------------------------------------------------

    /// The connection, if `requester` owns it in their household. Another
    /// member learns nothing: the answer is the same as an unknown id.
    async fn owned(
        &self,
        requester: Requester,
        id: ConnectionId,
    ) -> Result<Connection, FacadeError> {
        let connection = self
            .store
            .get_connection(id)
            .await
            .map_err(|_| FacadeError::NotFound)?
            .ok_or(FacadeError::NotFound)?;
        if connection.household_id != requester.household
            || connection.owner_user_id != requester.user
        {
            return Err(FacadeError::NotFound);
        }
        Ok(connection)
    }

    /// [`FacadeError::Conflict`] for a connection that is not its bank's
    /// active source: syncing it would import from the wrong source.
    async fn refuse_inactive(&self, connection: &Connection) -> Result<(), FacadeError> {
        match self.source_inactive(connection).await {
            Ok(false) => Ok(()),
            Ok(true) | Err(_) => Err(FacadeError::Conflict),
        }
    }

    /// The application, if `requester` owns it in their household. Another
    /// member learns nothing: the answer is the same as an unknown id.
    async fn owned_application(
        &self,
        requester: Requester,
        id: BankApplicationId,
    ) -> Result<BankApplication, FacadeError> {
        let application = self
            .store
            .get_bank_application(id)
            .await
            .map_err(|_| FacadeError::NotFound)?
            .ok_or(FacadeError::NotFound)?;
        if application.household_id != requester.household
            || application.owner_user_id != requester.user
        {
            return Err(FacadeError::NotFound);
        }
        Ok(application)
    }

    /// The member `requester` names, if they still belong to their household.
    async fn member(&self, requester: Requester) -> Result<solde_core_domain::User, FacadeError> {
        self.store
            .get_user(requester.user)
            .await
            .map_err(|_| FacadeError::Conflict)?
            .filter(|user| user.household_id == requester.household)
            .ok_or(FacadeError::NotFound)
    }

    /// The application's fields, opened from its sealed credentials.
    fn open_application_fields(
        &self,
        application: BankApplicationId,
        sealed: &str,
    ) -> Result<credentials::Fields, SyncError> {
        let bytes = self.open_application(application, sealed)?;
        let blob = std::str::from_utf8(&bytes)
            .map_err(|_| SyncError::Invalid("application credentials"))?;
        credentials::parse(blob).map_err(|_| SyncError::Invalid("application credentials"))
    }

    async fn application_secrets(&self, id: BankApplicationId) -> Result<String, SyncError> {
        Ok(self
            .store
            .bank_application_secrets(id)
            .await?
            .ok_or(SyncError::Gone)?
            .sealed_credentials)
    }

    async fn connection(&self, id: ConnectionId) -> Result<Connection, SyncError> {
        self.store.get_connection(id).await?.ok_or(SyncError::Gone)
    }

    async fn secrets(&self, id: ConnectionId) -> Result<ConnectionSecrets, SyncError> {
        self.store
            .connection_secrets(id)
            .await?
            .ok_or(SyncError::Gone)
    }

    async fn job(&self, job_id: &str) -> Result<SyncJob, FacadeError> {
        let id = job_id
            .parse::<solde_services::SyncJobId>()
            .map_err(|_| FacadeError::NotFound)?;
        self.store
            .get_sync_job(id)
            .await
            .map_err(|_| FacadeError::NotFound)?
            .ok_or(FacadeError::NotFound)
    }
}

impl SyncTrigger for SyncEngine {
    async fn trigger_background_sync(
        &self,
        requester: Requester,
        connection: ConnectionId,
    ) -> Result<SyncJobView, FacadeError> {
        let connection = self.owned(requester, connection).await?;
        self.refuse_inactive(&connection).await?;
        let job = self
            .store
            .ensure_sync_job(NewSyncJob {
                connection_id: connection.id,
                household_id: connection.household_id,
                requested_by: Some(requester.user),
                trigger: SyncTriggerKind::Mcp,
            })
            .await
            .map_err(|_| FacadeError::Conflict)?;
        self.publish_job(&connection, &job);
        Ok(view(&job))
    }

    async fn get_job(
        &self,
        requester: Requester,
        job_id: &str,
    ) -> Result<SyncJobView, FacadeError> {
        let job = self.job(job_id).await?;
        self.owned(requester, job.connection_id).await?;
        Ok(view(&job))
    }
}

impl InteractiveSync for SyncEngine {
    async fn request_interactive_sync(
        &self,
        requester: Requester,
        connection: ConnectionId,
    ) -> Result<SyncJobView, FacadeError> {
        let connection = self.owned(requester, connection).await?;
        self.refuse_inactive(&connection).await?;
        // An active job is taken over in place, never duplicated. A queued
        // job also becomes interactive, so the owner's request is not served
        // unattended; a running one cannot change context mid-flight.
        if let Some(active) = self
            .store
            .active_sync_job(connection.id)
            .await
            .map_err(|_| FacadeError::Conflict)?
        {
            return match active.status {
                SyncJobStatus::Queued | SyncJobStatus::NeedsUserAction => {
                    let taken = self
                        .store
                        .resume_sync_job(requester.user, connection.id, Utc::now())
                        .await
                        .map_err(|_| FacadeError::Conflict)?;
                    self.publish_job(&connection, &taken);
                    Ok(view(&taken))
                }
                _ => Err(FacadeError::Conflict),
            };
        }
        let job = self
            .store
            .ensure_sync_job(NewSyncJob {
                connection_id: connection.id,
                household_id: connection.household_id,
                requested_by: Some(requester.user),
                trigger: SyncTriggerKind::UserInteractive,
            })
            .await
            .map_err(|_| FacadeError::Conflict)?;
        self.publish_job(&connection, &job);
        Ok(view(&job))
    }
}

impl CredentialIntake for SyncEngine {
    async fn submit_credential(
        &self,
        requester: Requester,
        input: CredentialInput,
    ) -> Result<(), FacadeError> {
        let connection = self.owned(requester, input.connection).await?;
        // Same pipeline as at creation, so a blank optional field never
        // reaches the sealed blob (a connector would otherwise receive "  "
        // instead of nothing) and a blank optional signing key is accepted.
        // The manifest is the field schema.
        let manifest = self
            .connectors
            .manifest(&connection.connector_id)
            .ok_or(FacadeError::NotFound)?;
        let fields =
            credentials::parse(input.credential.as_str()).map_err(|_| FacadeError::Invalid)?;
        let fields = credentials::normalize(fields, &manifest);
        check_fields(&fields, &manifest)?;
        let blob = credentials::to_blob(&fields).map_err(|_| FacadeError::Invalid)?;
        let sealed = self
            .seal(connection.id, CREDENTIALS_DOMAIN, blob.as_bytes())
            .map_err(|_| FacadeError::Conflict)?;
        let updated = self
            .store
            .set_connection_credentials(connection.id, sealed)
            .await
            .map_err(|_| FacadeError::Conflict)?;
        if !updated {
            return Err(FacadeError::NotFound);
        }
        Ok(())
    }
}

impl ChallengeIntake for SyncEngine {
    async fn get_challenge(
        &self,
        requester: Requester,
        connection: ConnectionId,
    ) -> Result<Option<ChallengeView>, FacadeError> {
        let connection = self.owned(requester, connection).await?;
        let waiting = self.challenges.waiting(connection.id);
        Ok(waiting.map(|waiting| ChallengeView {
            challenge_id: waiting.id,
            connection: connection.id,
            kind: waiting.kind,
            url: waiting.url,
            keypad: waiting.keypad,
        }))
    }

    async fn answer_challenge(
        &self,
        requester: Requester,
        challenge_id: &str,
        answer: solde_sync_facade::SecretString,
    ) -> Result<(), FacadeError> {
        let connection = match self.challenges.connection_of(challenge_id) {
            Some(connection) => connection,
            None => return Err(FacadeError::NotFound),
        };
        let connection = self.owned(requester, connection).await?;
        let Some(waiting) = self.challenges.waiting(connection.id) else {
            return Err(FacadeError::NotFound);
        };
        let Some(response) = broker::response(waiting.kind, answer.as_str().to_owned()) else {
            return Err(FacadeError::NotFound);
        };
        if !self.challenges.answer(challenge_id, response) {
            return Err(FacadeError::NotFound);
        }
        Ok(())
    }
}

impl ConnectionDirectory for SyncEngine {
    fn connectors(&self) -> Vec<ConnectorInfo> {
        self.connectors
            .manifests()
            .iter()
            .filter_map(connector_info)
            .collect()
    }

    async fn aspsps(
        &self,
        connector_id: &str,
        credential: solde_sync_facade::SecretString,
        country: Option<String>,
    ) -> Result<Vec<AspspInfo>, FacadeError> {
        let manifest = self
            .connectors
            .manifest(connector_id)
            .filter(|manifest| manifest.stability != Stability::Planned)
            .ok_or(FacadeError::Invalid)?;
        let fields = credentials::parse(credential.as_str()).map_err(|_| FacadeError::Invalid)?;
        // A blank optional field is not a value: never hand it to the
        // connector as "". The lookup keeps what it needs (the application
        // id and its key), and `check_known` still refuses anything else.
        let fields = credentials::normalize(fields, &manifest);
        credentials::check_known(&fields, &manifest).map_err(|_| FacadeError::Invalid)?;
        let key_field = manifest
            .credential_fields
            .iter()
            .find(|field| field.kind == CredentialKind::SigningKey)
            .ok_or(FacadeError::Invalid)?;
        // The key signs the lookup only: it is never stored, and the
        // connector never receives it as text.
        let signer = {
            let pem = fields.get(key_field.name).ok_or(FacadeError::Invalid)?;
            RsaSigner::from_pkcs8_pem(pem).map_err(|_| FacadeError::Invalid)?
        };
        let built = self
            .connectors
            .build(connector_id, Some(Arc::new(signer)))
            .map_err(|_| FacadeError::Invalid)?;
        let set = credentials::into_set(fields, &manifest);
        let banks = built
            .connector
            .aspsps(&set, country.as_deref())
            .await
            .map_err(|error| match error {
                // Bad application id/key, or a connector that cannot list.
                ConnectorError::AuthFailed | ConnectorError::Unsupported => FacadeError::Invalid,
                _ => FacadeError::Unavailable,
            })?;
        Ok(banks
            .into_iter()
            .map(|bank| AspspInfo {
                name: bank.name,
                country: bank.country,
            })
            .collect())
    }

    async fn aspsps_for_application(
        &self,
        requester: Requester,
        application: BankApplicationId,
        country: Option<String>,
    ) -> Result<Vec<AspspInfo>, FacadeError> {
        let application = self.owned_application(requester, application).await?;
        let manifest = self
            .connectors
            .manifest(&application.connector_id)
            .filter(|manifest| manifest.stability != Stability::Planned)
            .ok_or(FacadeError::Invalid)?;
        let sealed = self
            .application_secrets(application.id)
            .await
            .map_err(|_| FacadeError::Conflict)?;
        let fields = self
            .open_application_fields(application.id, &sealed)
            .map_err(|_| FacadeError::Conflict)?;
        let signer = signing_key(&fields, &manifest)?;
        let built = self
            .connectors
            .build(&application.connector_id, Some(Arc::new(signer)))
            .map_err(|_| FacadeError::Invalid)?;
        let set = credentials::into_set(fields, &manifest);
        let banks = built
            .connector
            .aspsps(&set, country.as_deref())
            .await
            .map_err(|error| match error {
                ConnectorError::AuthFailed | ConnectorError::Unsupported => FacadeError::Invalid,
                _ => FacadeError::Unavailable,
            })?;
        Ok(banks
            .into_iter()
            .map(|bank| AspspInfo {
                name: bank.name,
                country: bank.country,
            })
            .collect())
    }

    async fn create_application(
        &self,
        requester: Requester,
        input: NewApplicationInput,
    ) -> Result<BankApplicationId, FacadeError> {
        let owner = self.member(requester).await?;
        if input.name.trim().is_empty() {
            return Err(FacadeError::Invalid);
        }
        let manifest = self
            .connectors
            .manifest(&input.connector_id)
            .filter(|manifest| manifest.stability != Stability::Planned)
            .ok_or(FacadeError::Invalid)?;
        // Only a connector that signs its requests has shared application
        // credentials to reuse.
        if !manifest
            .credential_fields
            .iter()
            .any(|field| field.kind == CredentialKind::SigningKey)
        {
            return Err(FacadeError::Invalid);
        }
        let fields =
            credentials::parse(input.credential.as_str()).map_err(|_| FacadeError::Invalid)?;
        let fields = credentials::normalize(fields, &manifest);
        credentials::check_application(&fields, &manifest).map_err(|_| FacadeError::Invalid)?;
        let blob = credentials::to_blob(&fields).map_err(|_| FacadeError::Invalid)?;
        // The seal binds the application id, which the store assigns: create
        // the row first with no credential, then seal and store it.
        let application = self
            .store
            .create_bank_application(NewBankApplication {
                household_id: requester.household,
                owner_user_id: owner.id,
                connector_id: manifest.id.to_owned(),
                name: input.name.trim().to_owned(),
                sealed_credentials: String::new(),
            })
            .await
            .map_err(|_| FacadeError::Conflict)?;
        let stored = async {
            let sealed = self
                .seal_application(application.id, blob.as_bytes())
                .map_err(|_| FacadeError::Conflict)?;
            let updated = self
                .store
                .set_bank_application_credentials(application.id, sealed)
                .await
                .map_err(|_| FacadeError::Conflict)?;
            if updated {
                Ok(())
            } else {
                Err(FacadeError::NotFound)
            }
        }
        .await;
        if let Err(err) = stored {
            // Never leave an application without its credential behind.
            let _ = self
                .store
                .delete_bank_application(owner.id, application.id)
                .await;
            return Err(err);
        }
        Ok(application.id)
    }

    async fn replace_application_credential(
        &self,
        requester: Requester,
        application: BankApplicationId,
        credential: solde_sync_facade::SecretString,
    ) -> Result<(), FacadeError> {
        let application = self.owned_application(requester, application).await?;
        let manifest = self
            .connectors
            .manifest(&application.connector_id)
            .ok_or(FacadeError::Invalid)?;
        if !manifest
            .credential_fields
            .iter()
            .any(|field| field.kind == CredentialKind::SigningKey)
        {
            return Err(FacadeError::Invalid);
        }
        let fields = credentials::parse(credential.as_str()).map_err(|_| FacadeError::Invalid)?;
        let fields = credentials::normalize(fields, &manifest);
        credentials::check_application(&fields, &manifest).map_err(|_| FacadeError::Invalid)?;
        let blob = credentials::to_blob(&fields).map_err(|_| FacadeError::Invalid)?;
        let sealed = self
            .seal_application(application.id, blob.as_bytes())
            .map_err(|_| FacadeError::Conflict)?;
        if !self
            .store
            .set_bank_application_credentials(application.id, sealed)
            .await
            .map_err(|_| FacadeError::Conflict)?
        {
            return Err(FacadeError::NotFound);
        }
        // The new application fields replace the ones sealed in each linked
        // connection, so its next sync signs with the new key. Nothing else
        // changes: no sync, no consent renewal.
        let mut failed = false;
        for connection in self
            .store
            .connections_for_application(application.id)
            .await
            .map_err(|_| FacadeError::Conflict)?
        {
            let attempt = async {
                let secrets = self.secrets(connection.id).await?;
                let connection_fields = {
                    let bytes = self.open(
                        connection.id,
                        CREDENTIALS_DOMAIN,
                        &secrets.sealed_credentials,
                    )?;
                    let blob = std::str::from_utf8(&bytes)
                        .map_err(|_| SyncError::Invalid("credentials"))?;
                    credentials::parse(blob).map_err(|_| SyncError::Invalid("credentials"))?
                };
                // The connection's own fields were checked when it was
                // created; they are re-sealed here as they are (normalized,
                // never re-checked): tightening a manifest's bounds must not
                // break a connection that already exists. The application's
                // fields were just checked.
                let merged = credentials::normalize(
                    credentials::merge_application(connection_fields, fields.clone()),
                    &manifest,
                );
                let blob =
                    credentials::to_blob(&merged).map_err(|_| SyncError::Invalid("credentials"))?;
                let sealed = self.seal(connection.id, CREDENTIALS_DOMAIN, blob.as_bytes())?;
                self.store
                    .set_connection_credentials(connection.id, sealed)
                    .await
                    .map_err(SyncError::Store)?;
                Ok::<(), SyncError>(())
            }
            .await;
            if let Err(error) = attempt {
                failed = true;
                tracing::warn!(
                    application = %application.id,
                    connection = %connection.id,
                    error = %error,
                    "cannot re-seal the application's new credentials into a connection"
                );
            }
        }
        if failed {
            return Err(FacadeError::Conflict);
        }
        Ok(())
    }

    async fn create_connection(
        &self,
        requester: Requester,
        input: NewConnectionInput,
    ) -> Result<ConnectionId, FacadeError> {
        let owner = self.member(requester).await?;
        let manifest = self
            .connectors
            .manifest(&input.connector_id)
            .filter(|manifest| manifest.stability != Stability::Planned)
            .ok_or(FacadeError::Invalid)?;
        // The connection's own fields first; the stored application's fields
        // then win, so a stale copy sent by a client never overrides the
        // application secret.
        let mut fields =
            credentials::parse(input.credential.as_str()).map_err(|_| FacadeError::Invalid)?;
        let application = match input.application {
            Some(id) => {
                let application = self.owned_application(requester, id).await?;
                if application.connector_id != manifest.id {
                    return Err(FacadeError::Invalid);
                }
                let sealed = self
                    .application_secrets(id)
                    .await
                    .map_err(|_| FacadeError::Conflict)?;
                let application_fields = self
                    .open_application_fields(id, &sealed)
                    .map_err(|_| FacadeError::Conflict)?;
                fields = credentials::merge_application(fields, application_fields);
                Some(application)
            }
            None => None,
        };
        fields = credentials::normalize(fields, &manifest);
        check_fields(&fields, &manifest)?;
        let blob = credentials::to_blob(&fields).map_err(|_| FacadeError::Invalid)?;
        // The seal binds the connection id, which the store assigns: create
        // the row first with no credential, then seal and store it. No job
        // can run in between (none exists yet).
        let connection = self
            .store
            .create_connection(NewConnection {
                household_id: requester.household,
                owner_user_id: owner.id,
                connector_id: manifest.id.to_owned(),
                sealed_credentials: String::new(),
                sealed_session: None,
            })
            .await
            .map_err(|_| FacadeError::Conflict)?;
        let stored = async {
            let sealed = self
                .seal(connection.id, CREDENTIALS_DOMAIN, blob.as_bytes())
                .map_err(|_| FacadeError::Conflict)?;
            self.store
                .set_connection_credentials(connection.id, sealed)
                .await
                .map_err(|_| FacadeError::Conflict)?;
            if let Some(application) = &application {
                self.store
                    .set_connection_application(connection.id, Some(application.id))
                    .await
                    .map_err(|_| FacadeError::Conflict)?;
            }
            self.store
                .set_sync_schedule(solde_services::default_schedule(connection.id, Utc::now()))
                .await
                .map_err(|_| FacadeError::Conflict)
        }
        .await;
        if let Err(err) = stored {
            // Never leave a connection without its credential behind.
            let _ = self.store.delete_connection(owner.id, connection.id).await;
            return Err(err);
        }
        Ok(connection.id)
    }

    async fn source_status(
        &self,
        requester: Requester,
        connection: ConnectionId,
    ) -> Result<SourceStatus, FacadeError> {
        let connection = self.owned(requester, connection).await?;
        if connection.connector_id == ENABLE_BANKING_CONNECTOR_ID {
            return Ok(SourceStatus {
                active: SourceKind::EnableBanking,
                proposal: None,
            });
        }
        let state = self
            .store
            .connection_source_state(connection.id)
            .await
            .map_err(|_| FacadeError::Conflict)?
            .ok_or(FacadeError::NotFound)?;
        let bank = self
            .bank_source(&connection, &state)
            .await
            .map_err(|_| FacadeError::Conflict)?;
        Ok(SourceStatus {
            active: source_kind(bank.active()),
            proposal: bank
                .proposal()
                .filter(|_| !state.proposal_dismissed)
                .map(|proposal| facade_offer(proposal.offer)),
        })
    }

    async fn choose_source(
        &self,
        requester: Requester,
        connection: ConnectionId,
        source: SourceKind,
    ) -> Result<(), SourceChoiceError> {
        let connection = self.owned(requester, connection).await?;
        if connection.connector_id == ENABLE_BANKING_CONNECTOR_ID {
            return Err(SourceChoiceError::NotADirectConnection);
        }
        let state = self
            .store
            .connection_source_state(connection.id)
            .await
            .map_err(|_| FacadeError::Conflict)?
            .ok_or(FacadeError::NotFound)?;
        let mut bank = self
            .bank_source(&connection, &state)
            .await
            .map_err(|_| FacadeError::Conflict)?;
        let to = match source {
            SourceKind::Direct => SyncSource::Direct,
            SourceKind::EnableBanking => SyncSource::EnableBanking,
        };
        // The rules of ADR-0001, exactly as the state machine applies them.
        bank.switch_on_user_request(to).map_err(|err| match err {
            SwitchError::AlreadyActive => SourceChoiceError::AlreadyActive,
            SwitchError::NoEnableBankingConnection => SourceChoiceError::EnableBankingRequired,
        })?;
        let stored = match bank.active() {
            SyncSource::Direct => SyncSourceKind::Direct,
            SyncSource::EnableBanking => SyncSourceKind::EnableBanking,
        };
        let updated = self
            .store
            .set_connection_source(connection.id, stored)
            .await
            .map_err(|_| FacadeError::Conflict)?;
        if !updated {
            return Err(FacadeError::NotFound.into());
        }
        tracing::info!(connection = %connection.id, ?stored, "source changed on the owner's request");
        Ok(())
    }
}

impl SyncEvents for SyncEngine {
    fn subscribe(&self, requester: Requester) -> Box<dyn EventStream> {
        Box::new(self.events.subscribe(requester))
    }
}

/// The member a connection's events are for: its owner.
fn owner_of(connection: &Connection) -> Requester {
    Requester {
        user: connection.owner_user_id,
        household: connection.household_id,
    }
}

/// Checks already-parsed fields against the connector's manifest.
fn check_fields(
    fields: &credentials::Fields,
    manifest: &ConnectorManifest,
) -> Result<(), FacadeError> {
    credentials::check(fields, manifest)
        .and_then(|()| credentials::check_signing_keys(fields, manifest))
        .map_err(|_| FacadeError::Invalid)
}

/// The RSA signer of a parsed credential or application: the connector never
/// receives the key as text.
fn signing_key(
    fields: &credentials::Fields,
    manifest: &ConnectorManifest,
) -> Result<RsaSigner, FacadeError> {
    let key_field = manifest
        .credential_fields
        .iter()
        .find(|field| field.kind == CredentialKind::SigningKey)
        .ok_or(FacadeError::Invalid)?;
    let pem = fields.get(key_field.name).ok_or(FacadeError::Invalid)?;
    RsaSigner::from_pkcs8_pem(pem).map_err(|_| FacadeError::Invalid)
}

/// A manifest as the API offers it; planned connectors are not offered.
fn connector_info(manifest: &ConnectorManifest) -> Option<ConnectorInfo> {
    let stability = match manifest.stability {
        Stability::Experimental => ConnectorStability::Experimental,
        Stability::Stable => ConnectorStability::Stable,
        Stability::Planned => return None,
    };
    Some(ConnectorInfo {
        id: manifest.id.to_owned(),
        display_name: manifest.display_name.to_owned(),
        setup_flow: manifest.setup_flow.to_owned(),
        stability,
        credential_fields: manifest
            .credential_fields
            .iter()
            .map(|field| CredentialFieldInfo {
                name: field.name.to_owned(),
                label: field.label.to_owned(),
                kind: match field.kind {
                    CredentialKind::Text => CredentialFieldKind::Text,
                    CredentialKind::Digits => CredentialFieldKind::Digits,
                    CredentialKind::SigningKey => CredentialFieldKind::SigningKey,
                    // A secret, or a kind this build does not know: masked.
                    _ => CredentialFieldKind::Secret,
                },
                required: field.required,
                constraints: FieldConstraintsInfo {
                    exact_length: field.constraints.exact_length,
                    min_length: field.constraints.min_length,
                    max_length: field.constraints.max_length,
                },
            })
            .collect(),
    })
}

fn source_kind(source: SyncSource) -> SourceKind {
    match source {
        SyncSource::Direct => SourceKind::Direct,
        SyncSource::EnableBanking => SourceKind::EnableBanking,
    }
}

fn facade_offer(offer: EnableBankingOffer) -> FacadeOffer {
    match offer {
        EnableBankingOffer::Switch => FacadeOffer::Switch,
        EnableBankingOffer::SetUp => FacadeOffer::SetUp,
    }
}

/// Why a job waits for its owner, from how its run ended.
fn action_reason(result: &Result<(), SyncError>) -> ActionReason {
    match result {
        Err(SyncError::Connector(err)) => match err {
            ConnectorError::SessionExpired => ActionReason::SessionExpired,
            ConnectorError::OtpRejected => ActionReason::ChallengeRejected,
            ConnectorError::ChallengeCancelled => ActionReason::ChallengeCancelled,
            ConnectorError::ChallengeTimeout => ActionReason::ChallengeExpired,
            ConnectorError::CallbackRejected { .. } => ActionReason::CallbackRejected,
            _ => ActionReason::StrongAuthRequired,
        },
        _ => ActionReason::StrongAuthRequired,
    }
}

impl solde_sync_facade::ConsentCallback for SyncEngine {
    fn complete_redirect<'a>(
        &'a self,
        connector_id: &'a str,
        query: solde_sync_facade::SecretString,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), FacadeError>> + Send + 'a>>
    {
        Box::pin(async move {
            let Some(callback_url) = consent_callback_url(&self.config, connector_id) else {
                return Err(FacadeError::NotFound);
            };
            // The bank's query carries the state and the authorization code:
            // it is never logged, and the connector verifies it
            // (constant-time state check) before using it.
            let mut full = callback_url.clone();
            if !query.as_str().is_empty() {
                full.set_query(Some(query.as_str()));
            }
            let state = full
                .query_pairs()
                .find(|(key, _)| key == "state")
                .map(|(_, value)| value.into_owned())
                .ok_or(FacadeError::NotFound)?;
            let hash = solde_services::hash_token(&state);
            let Some((challenge_id, expected)) =
                self.challenges.resolve_redirect(&hash, connector_id)
            else {
                return Err(FacadeError::NotFound);
            };
            if expected != callback_url {
                return Err(FacadeError::NotFound);
            }
            let response = ChallengeResponse::Redirected {
                callback_url: SecretString::new(full.to_string()),
            };
            if !self.challenges.answer(&challenge_id, response) {
                return Err(FacadeError::NotFound);
            }
            Ok(())
        })
    }
}

/// Commits an unattended re-login's write-ahead markers on the job, fenced by
/// its lease and outside the run's store transaction (ADR-0005 § 2).
///
/// A marker that cannot be committed refuses what it guards (the context then
/// sends nothing, or the connector stops); the reason is kept for the engine,
/// which knows whether anything was sent.
struct JobLedger<'a> {
    store: &'a dyn Store,
    lease: &'a SyncJobLease,
    failure: std::sync::Mutex<Option<SyncError>>,
}

impl<'a> JobLedger<'a> {
    fn new(store: &'a dyn Store, lease: &'a SyncJobLease) -> Self {
        Self {
            store,
            lease,
            failure: std::sync::Mutex::new(None),
        }
    }

    async fn commit(&self, marker: ReloginMarker) -> Result<(), ConnectorError> {
        let failure = match self.store.mark_sync_job_relogin(self.lease, marker).await {
            Ok(true) => return Ok(()),
            // The token moved, or the job already holds a later marker.
            Ok(false) => SyncError::LeaseLost,
            Err(err) => SyncError::Store(err),
        };
        tracing::warn!(job = %self.lease.job.id, ?marker, "cannot commit the re-login marker");
        if let Ok(mut slot) = self.failure.lock() {
            slot.get_or_insert(failure);
        }
        // Stop the login: without the marker, the password must not go out.
        Err(ConnectorError::ScaRequired)
    }

    /// Why a marker could not be committed, if one could not.
    fn take_failure(&self) -> Option<SyncError> {
        self.failure.lock().ok().and_then(|mut slot| slot.take())
    }
}

#[async_trait]
impl ReloginLedger for JobLedger<'_> {
    async fn password_sent(&self) -> Result<(), ConnectorError> {
        self.commit(ReloginMarker::Sent).await
    }

    async fn password_accepted(&self) -> Result<(), ConnectorError> {
        self.commit(ReloginMarker::Accepted).await
    }
}

/// Forgets a connection's consent registrations when a run ends, however it
/// ends: an aborted job never reaches the explicit cleanup after `login`.
struct ClearRedirectsOnDrop<'a> {
    challenges: &'a ChallengeRegistry,
    connection: ConnectionId,
}

impl Drop for ClearRedirectsOnDrop<'_> {
    fn drop(&mut self) {
        self.challenges.clear_redirects(self.connection);
    }
}

/// Only an interactive job the connection owner started may surface a 2FA
/// challenge: everything else runs unattended.
fn may_interact(lease: &SyncJobLease, connection: &Connection) -> bool {
    lease.job.trigger.may_interact() && lease.job.requested_by == Some(connection.owner_user_id)
}

/// The consent callback URL for one connector, from the instance's public
/// URL. `None` when no public URL is configured or it cannot form a URL.
fn consent_callback_url(config: &SyncConfig, connector_id: &str) -> Option<Url> {
    let base = config.public_url.as_deref()?.trim_end_matches('/');
    Url::parse(&format!("{base}/api/v1/connectors/{connector_id}/callback")).ok()
}

/// How a run ends, as the store records it.
fn outcome(
    config: &SyncConfig,
    result: &Result<(), SyncError>,
    attempts: u32,
    now: Timestamp,
) -> SyncJobOutcome {
    match result {
        Ok(()) => SyncJobOutcome::Succeeded,
        Err(SyncError::Invalid(_)) | Err(SyncError::Gone) => SyncJobOutcome::Failed,
        // Defensive: `run_lease` returns before classifying once the heartbeat
        // reports the lease lost, so this arm is never reached in practice.
        Err(SyncError::LeaseLost) => SyncJobOutcome::Failed,
        // A sealed blob that does not open (wrong key, tampered data) never
        // heals: retrying would only cost three pointless attempts.
        Err(SyncError::Vault) => SyncJobOutcome::Failed,
        // A spent password attempt is never retried (ADR-0005 § 3).
        Err(SyncError::ReloginUnconfirmed) => SyncJobOutcome::Failed,
        // A store failure is transient (a hiccup, a busy lock).
        Err(SyncError::Store(_)) => retry_or_fail(config, attempts, None, now),
        Err(SyncError::Connector(err)) => connector_outcome(config, err, attempts, now),
    }
}

/// The retry policy for one connector failure.
fn connector_outcome(
    config: &SyncConfig,
    err: &ConnectorError,
    attempts: u32,
    now: Timestamp,
) -> SyncJobOutcome {
    match err {
        ConnectorError::Network(_) => retry_or_fail(config, attempts, None, now),
        ConnectorError::RateLimited { retry_after } => {
            // `retry_after` says WHEN to retry, not whether a retry is
            // allowed: the shared budget still bounds it, so a bank that
            // keeps answering 429 cannot hold a job forever.
            let delay = retry_after.map(|asked| asked.min(MAX_RATE_LIMIT_DELAY));
            retry_or_fail(config, attempts, delay, now)
        }
        // Strong auth in Unattended mode, or a session the connector could
        // not refresh: only the owner can unblock this.
        ConnectorError::ScaRequired | ConnectorError::SessionExpired => {
            SyncJobOutcome::NeedsUserAction
        }
        ConnectorError::AuthFailed
        | ConnectorError::Broken { .. }
        | ConnectorError::Unsupported => SyncJobOutcome::Failed,
        ConnectorError::OtpRejected
        | ConnectorError::ChallengeCancelled
        | ConnectorError::ChallengeTimeout
        | ConnectorError::CallbackRejected { .. } => SyncJobOutcome::NeedsUserAction,
        // A new connector failure kind: fail closed, never retry blind.
        _ => SyncJobOutcome::Failed,
    }
}

/// The next retry, or a permanent failure once the budget is spent.
/// `attempts` counts claims, so the first run is attempt 1.
///
/// `delay` is the connector's own wish (a `retry_after`); it only chooses
/// when the retry happens. The budget is checked first, so no connector hint
/// can extend it.
fn retry_or_fail(
    config: &SyncConfig,
    attempts: u32,
    delay: Option<Duration>,
    now: Timestamp,
) -> SyncJobOutcome {
    let used = attempts.saturating_sub(1);
    let Ok(used) = usize::try_from(used) else {
        return SyncJobOutcome::Failed;
    };
    let Some(backoff) = config.retry_delays.get(used) else {
        return SyncJobOutcome::Failed;
    };
    let delay = delay.filter(|delay| !delay.is_zero()).unwrap_or(*backoff);
    SyncJobOutcome::Retry {
        at: now + chrono_duration(delay),
    }
}

/// The value of a portfolio, in minor units of `account_currency`.
///
/// A position is valued at its market value when the bank gives one, else at
/// quantity × price (the latest quote in the same currency), else at quantity
/// × average cost. The whole portfolio is valued only when every holding can
/// be, and in the account's own currency: a position or quote in another
/// currency leaves the balance unknown rather than mixing amounts. An empty
/// portfolio has no value to report (the bank may have answered nothing, which
/// is not zero).
fn portfolio_value_minor(
    positions: &[solde_connector_sdk::RemotePosition],
    quotes: &[solde_connector_sdk::RemoteQuote],
    account_currency: solde_connector_sdk::Currency,
) -> Option<i64> {
    if positions.is_empty() {
        return None;
    }
    let mut total: i128 = 0;
    for position in positions {
        if position.currency != account_currency {
            return None;
        }
        total = total.checked_add(position_value(position, quotes)?)?;
    }
    i64::try_from(total).ok()
}

fn position_value(
    position: &solde_connector_sdk::RemotePosition,
    quotes: &[solde_connector_sdk::RemoteQuote],
) -> Option<i128> {
    if let Some(value) = position.market_value_minor {
        return Some(i128::from(value));
    }
    let quoted = position.unit_price.or_else(|| {
        let isin = position.isin.as_deref()?;
        quotes
            .iter()
            .find(|quote| quote.isin.as_str() == isin && quote.currency == position.currency)
            .map(|quote| quote.price)
    });
    let unit = quoted.or(position.unit_cost)?;
    value_in_minor(position.quantity, unit, position.currency.minor_digits())
}

/// `quantity × unit price`, in minor units of a currency with `minor_digits`
/// decimals, rounded half away from zero. Exact until the last rounding: a
/// unit price often carries more decimals than the currency.
fn value_in_minor(
    quantity: solde_connector_sdk::Quantity,
    unit: solde_connector_sdk::Quantity,
    minor_digits: u32,
) -> Option<i128> {
    let divisor = 10_i128.checked_pow(quantity.scale().checked_add(unit.scale())?)?;
    let product = i128::from(quantity.mantissa()).checked_mul(i128::from(unit.mantissa()))?;
    let product = product.checked_mul(10_i128.checked_pow(minor_digits)?)?;
    let bias = product.signum().checked_mul(divisor / 2)?;
    Some(product.checked_add(bias)? / divisor)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_portfolio_is_valued_at_market_then_price_then_cost() {
        fn decimal(text: &str) -> solde_connector_sdk::Quantity {
            text.parse().expect("a valid decimal")
        }
        let eur = solde_connector_sdk::Currency::EUR;
        let quantity = decimal("1.5");
        let with = |price: Option<&str>, cost: Option<&str>| {
            solde_connector_sdk::RemotePosition::new("EXAMPLE", quantity, eur)
                .with_isin(Some("XX0000000001".to_owned()))
                .with_unit_price(price.map(decimal))
                .with_unit_cost(cost.map(decimal))
        };
        let quote = solde_connector_sdk::RemoteQuote::new("XX0000000001", decimal("10.00"), eur);
        // No price: the average cost stands in (1.5 × 8.00 = 12.00).
        assert_eq!(
            portfolio_value_minor(&[with(None, Some("8.00"))], &[], eur),
            Some(1_200)
        );
        // A quote wins over the cost (1.5 × 10.00 = 15.00).
        assert_eq!(
            portfolio_value_minor(
                &[with(None, Some("8.00"))],
                std::slice::from_ref(&quote),
                eur
            ),
            Some(1_500)
        );
        // A unit price wins over a quote.
        assert_eq!(
            portfolio_value_minor(&[with(Some("9.00"), Some("8.00"))], &[quote], eur),
            Some(1_350)
        );
        // Nothing to value: unknown, not zero.
        assert_eq!(portfolio_value_minor(&[with(None, None)], &[], eur), None);
        assert_eq!(portfolio_value_minor(&[], &[], eur), None);
    }

    #[test]
    fn a_price_with_more_decimals_than_the_currency_is_not_lost() {
        let quantity = solde_connector_sdk::Quantity::new(1, 3).expect("0.001");
        let position = solde_connector_sdk::RemotePosition::new(
            "EXAMPLE",
            quantity,
            solde_connector_sdk::Currency::EUR,
        )
        .with_unit_cost(Some("97.1234".parse().expect("a valid decimal")));
        // 0.001 × 97.1234 = 0.0971234 → 0.10 EUR (10 minor units).
        assert_eq!(
            portfolio_value_minor(&[position], &[], solde_connector_sdk::Currency::EUR),
            Some(10)
        );
    }

    #[test]
    fn a_negative_position_rounds_away_from_zero() {
        // A short position: -1.5 × 8.005 = -12.0075 → -12.01 EUR (-1201).
        let position = solde_connector_sdk::RemotePosition::new(
            "EXAMPLE",
            "-1.5".parse().expect("a valid decimal"),
            solde_connector_sdk::Currency::EUR,
        )
        .with_unit_cost(Some("8.005".parse().expect("a valid decimal")));
        assert_eq!(
            portfolio_value_minor(&[position], &[], solde_connector_sdk::Currency::EUR),
            Some(-1_201)
        );
    }

    #[test]
    fn a_currency_mismatch_leaves_the_balance_unknown() {
        fn decimal(text: &str) -> solde_connector_sdk::Quantity {
            text.parse().expect("a valid decimal")
        }
        let eur = solde_connector_sdk::Currency::EUR;
        let usd = solde_connector_sdk::Currency::USD;
        // A quote in another currency is ignored, so the cost stands in.
        let position = solde_connector_sdk::RemotePosition::new("EXAMPLE", decimal("2"), eur)
            .with_isin(Some("XX0000000001".to_owned()))
            .with_unit_cost(Some(decimal("8.00")));
        let usd_quote =
            solde_connector_sdk::RemoteQuote::new("XX0000000001", decimal("10.00"), usd);
        assert_eq!(
            portfolio_value_minor(std::slice::from_ref(&position), &[usd_quote], eur),
            Some(1_600),
            "a quote in another currency never values a EUR position"
        );
        // A position the bank reports in another currency: no conversion.
        let usd_position = solde_connector_sdk::RemotePosition::new("EXAMPLE", decimal("2"), usd)
            .with_unit_cost(Some(decimal("8.00")));
        assert_eq!(
            portfolio_value_minor(&[position, usd_position], &[], eur),
            None
        );
    }

    #[test]
    fn an_extreme_quantity_and_unit_never_overflow_the_rounding() {
        let high = solde_connector_sdk::Quantity::new(i64::MAX, 0).expect("valid");
        // The checked multiplication gives up rather than wrapping.
        assert_eq!(value_in_minor(high, high, 2), None);
        let scaled = solde_connector_sdk::Quantity::new(i64::MAX, 18).expect("valid");
        // Large scales go through the rounding step without panicking.
        assert!(value_in_minor(scaled, scaled, 0).is_some());
    }

    fn config() -> SyncConfig {
        SyncConfig::default()
    }

    #[test]
    fn retries_follow_the_budget_then_fail() {
        let now = Utc::now();
        for (attempts, expected) in [(1, true), (3, true), (4, false)] {
            let retry = matches!(
                retry_or_fail(&config(), attempts, None, now),
                SyncJobOutcome::Retry { .. }
            );
            assert_eq!(retry, expected, "attempt {attempts}");
        }
    }

    #[test]
    fn permanent_connector_errors_fail_at_once() {
        let now = Utc::now();
        for error in [
            ConnectorError::AuthFailed,
            ConnectorError::Unsupported,
            ConnectorError::broken("changed"),
        ] {
            assert_eq!(
                connector_outcome(&config(), &error, 1, now),
                SyncJobOutcome::Failed
            );
        }
    }

    #[test]
    fn strong_auth_waits_for_the_owner() {
        let now = Utc::now();
        for error in [
            ConnectorError::ScaRequired,
            ConnectorError::SessionExpired,
            ConnectorError::OtpRejected,
            ConnectorError::ChallengeCancelled,
            ConnectorError::ChallengeTimeout,
        ] {
            assert_eq!(
                connector_outcome(&config(), &error, 1, now),
                SyncJobOutcome::NeedsUserAction
            );
        }
    }

    #[test]
    fn network_errors_retry_until_the_budget_is_spent() {
        let now = Utc::now();
        assert!(matches!(
            connector_outcome(
                &config(),
                &ConnectorError::Network("timeout".to_owned()),
                1,
                now
            ),
            SyncJobOutcome::Retry { .. }
        ));
        assert_eq!(
            connector_outcome(
                &config(),
                &ConnectorError::Network("timeout".to_owned()),
                9,
                now
            ),
            SyncJobOutcome::Failed
        );
    }

    #[test]
    fn rate_limits_respect_their_delay() {
        let now = Utc::now();
        let outcome = connector_outcome(
            &config(),
            &ConnectorError::RateLimited {
                retry_after: Some(Duration::from_secs(120)),
            },
            1,
            now,
        );
        assert!(matches!(
            outcome,
            SyncJobOutcome::Retry { at } if at > now + chrono::Duration::seconds(60)
        ));
    }

    #[test]
    fn rate_limits_cannot_bypass_the_retry_budget() {
        let now = Utc::now();
        let spent = config().retry_delays.len() as u32 + 1;
        // The last attempt fails whatever the bank asks for.
        assert_eq!(
            connector_outcome(
                &config(),
                &ConnectorError::RateLimited {
                    retry_after: Some(Duration::from_secs(120)),
                },
                spent,
                now,
            ),
            SyncJobOutcome::Failed
        );
        // The attempt before it still gets its retry.
        assert!(matches!(
            connector_outcome(
                &config(),
                &ConnectorError::RateLimited {
                    retry_after: Some(Duration::from_secs(120)),
                },
                spent - 1,
                now,
            ),
            SyncJobOutcome::Retry { .. }
        ));
    }

    #[test]
    fn a_rate_limit_without_a_usable_delay_falls_back_to_the_backoff() {
        let now = Utc::now();
        for retry_after in [None, Some(Duration::ZERO)] {
            let outcome = connector_outcome(
                &config(),
                &ConnectorError::RateLimited { retry_after },
                1,
                now,
            );
            assert!(
                matches!(
                    outcome,
                    SyncJobOutcome::Retry { at } if at == now + chrono::Duration::seconds(1)
                ),
                "{retry_after:?}: {outcome:?}"
            );
        }
    }

    #[test]
    fn a_huge_rate_limit_delay_is_capped() {
        let now = Utc::now();
        let outcome = connector_outcome(
            &config(),
            &ConnectorError::RateLimited {
                retry_after: Some(Duration::from_secs(48 * 60 * 60)),
            },
            1,
            now,
        );
        assert!(
            matches!(
                outcome,
                SyncJobOutcome::Retry { at } if at == now + chrono::Duration::hours(6)
            ),
            "{outcome:?}"
        );
    }

    #[test]
    fn invalid_data_fails_without_retrying() {
        let result = Err(SyncError::Invalid("transaction"));
        assert_eq!(
            outcome(&config(), &result, 1, Utc::now()),
            SyncJobOutcome::Failed
        );
    }

    #[test]
    fn a_vault_error_is_permanent() {
        // A wrong key or a tampered blob never heals: no retries.
        let result = Err(SyncError::Vault);
        assert_eq!(
            outcome(&config(), &result, 1, Utc::now()),
            SyncJobOutcome::Failed
        );
    }

    #[test]
    fn a_spent_relogin_attempt_is_never_retried() {
        // Whatever the attempt count, the password is not sent again.
        let result = Err(SyncError::ReloginUnconfirmed);
        for attempts in 1..=3 {
            assert_eq!(
                outcome(&config(), &result, attempts, Utc::now()),
                SyncJobOutcome::Failed
            );
        }
    }

    #[test]
    fn only_the_owner_started_interactive_job_may_interact() {
        let connection = Connection {
            id: ConnectionId::from_u128(1),
            household_id: solde_core_domain::HouseholdId::from_u128(2),
            owner_user_id: solde_core_domain::UserId::from_u128(3),
            connector_id: "fake-bank".to_owned(),
        };
        let lease = |trigger, requested_by| SyncJobLease {
            job: SyncJob {
                id: solde_core_domain::SyncJobId::from_u128(4),
                connection_id: connection.id,
                household_id: connection.household_id,
                requested_by,
                trigger,
                status: SyncJobStatus::Running,
                attempts: 1,
                lease_expires_at: None,
                next_attempt_at: None,
                created_at: Utc::now(),
                finished_at: None,
                relogin: None,
            },
            worker: "test".to_owned(),
            token: 1,
        };
        let owner = Some(connection.owner_user_id);
        let other = Some(solde_core_domain::UserId::from_u128(9));
        assert!(may_interact(
            &lease(SyncTriggerKind::UserInteractive, owner),
            &connection
        ));
        assert!(!may_interact(
            &lease(SyncTriggerKind::UserInteractive, other),
            &connection
        ));
        assert!(!may_interact(
            &lease(SyncTriggerKind::UserInteractive, None),
            &connection
        ));
        assert!(!may_interact(
            &lease(SyncTriggerKind::Scheduled, owner),
            &connection
        ));
        assert!(!may_interact(
            &lease(SyncTriggerKind::Mcp, owner),
            &connection
        ));
    }
}
