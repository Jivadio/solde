// SPDX-License-Identifier: AGPL-3.0-or-later
//! End-to-end checks of the sync engine against the fake bank, replayed
//! offline from its committed fixtures.
//!
//! The scenario the issue asks for: a connection whose saved session has
//! expired, first synced by the scheduler (unattended) and then through the
//! MCP entry point: both must end in `needs_user_action` without ever asking
//! the bank for an OTP. Only the owner's interactive retry sends a login (one
//! OTP), and a second sync stores nothing twice.

use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use solde_connector_sdk::{Clock, ConnectorError, NaiveDate};
use solde_core_domain::{ConnectionId, SyncJobStatus, SyncTriggerKind};
use solde_secrets::Vault;
use solde_services::{NewConnection, NewMemberInput, Store, SyncSchedule};
use solde_sync::{
    BuiltConnector, ConnectorSource, MasterKey, RegistryConnectors, SyncConfig, SyncEngine,
};
use solde_sync_facade::{
    ChallengeIntake, ChallengeKind, CredentialInput, CredentialIntake, InteractiveSync, Requester,
    SecretString, SyncJobStatus as FacadeStatus, SyncTrigger,
};

const FAKE_HASH: &str = "$argon2id$v=19$m=19456,t=2,p=1$ZmFrZXNhbHQ$ZmFrZWhhc2hmb3J0ZXN0cw";

/// A saved fake-bank session the fixture clock (2026-01-15) already expired.
const EXPIRED_SESSION: &[u8] = br#"{"token":"tok-fake-expired","valid_until":"2026-01-10"}"#;

/// The date the fake bank's fixtures were "recorded" on.
fn fixture_today() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 1, 15).expect("valid date")
}

/// The demo bank replays its fixtures with a clock fixed at their own date,
/// so the engine must ask for that date's window, not the machine's.
struct FixtureConnectors {
    inner: RegistryConnectors,
}

impl ConnectorSource for FixtureConnectors {
    fn build(&self, connector_id: &str) -> Result<BuiltConnector, ConnectorError> {
        let mut built = self.inner.build(connector_id)?;
        built.clock = Clock::fixed(fixture_today());
        Ok(built)
    }

    fn manifest(&self, connector_id: &str) -> Option<solde_connector_sdk::ConnectorManifest> {
        self.inner.manifest(connector_id)
    }
}

/// An obviously fake master key: bytes 0..32 in base64.
fn fake_key() -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode((0u8..32).collect::<Vec<u8>>())
}

/// The session blob sealed the way the engine seals it (`session` AAD domain,
/// one row per connection).
fn sealed_expired_session(connection: ConnectionId) -> String {
    let key = MasterKey::from_base64(&fake_key()).expect("valid key");
    let vault = Vault::new(&key, 1);
    let sealed = vault
        .seal(
            connection.to_string().as_bytes(),
            b"session",
            1,
            EXPIRED_SESSION,
        )
        .expect("seal");
    serde_json::to_string(&sealed).expect("serialize")
}

/// A household with one member and one fake-bank connection they own, whose
/// saved session has expired.
async fn setup() -> (Arc<dyn Store>, Requester, ConnectionId) {
    let store: Arc<dyn Store> = solde_services::connect("sqlite::memory:")
        .await
        .expect("in-memory store");
    let (household, alice) = solde_services::bootstrap(
        &*store,
        "Fake home",
        NewMemberInput {
            name: "Alice Test".to_owned(),
            email: "alice@example.test".to_owned(),
            password_hash: FAKE_HASH.to_owned(),
        },
    )
    .await
    .expect("bootstrap");
    let connection = store
        .create_connection(NewConnection {
            household_id: household.id,
            owner_user_id: alice.id,
            connector_id: "fake-bank".to_owned(),
            sealed_credentials: "placeholder".to_owned(),
            sealed_session: None,
        })
        .await
        .expect("connection");
    store
        .set_connection_session(connection.id, Some(sealed_expired_session(connection.id)))
        .await
        .expect("session");
    (
        store,
        Requester {
            user: alice.id,
            household: household.id,
        },
        connection.id,
    )
}

fn engine(store: Arc<dyn Store>) -> Arc<SyncEngine> {
    engine_with(store, SyncConfig::with_worker("test-worker"))
}

fn engine_with(store: Arc<dyn Store>, config: SyncConfig) -> Arc<SyncEngine> {
    let key = MasterKey::from_base64(&fake_key()).expect("valid key");
    Arc::new(SyncEngine::new(
        store,
        &key,
        1,
        Arc::new(FixtureConnectors {
            inner: RegistryConnectors::new(),
        }),
        config,
    ))
}

/// The credentials blob the API would send: the fake bank's two fields.
async fn submit_credentials(engine: &SyncEngine, requester: Requester, connection: ConnectionId) {
    engine
        .submit_credential(
            requester,
            CredentialInput {
                connection,
                credential: SecretString::new(
                    r#"{"username":"jane.doe","password":"not-a-real-password"}"#.to_owned(),
                ),
            },
        )
        .await
        .expect("credentials");
}

#[tokio::test]
async fn unattended_syncs_wait_for_the_owner_then_an_interactive_one_runs() {
    let (store, requester, connection) = setup().await;
    let engine = engine(Arc::clone(&store));
    submit_credentials(&engine, requester, connection).await;

    // The scheduler's run: the saved session has expired, so the fake bank
    // would have to ask for an OTP. Unattended, it stops before sending
    // anything.
    let session_before = store
        .connection_secrets(connection)
        .await
        .expect("secrets")
        .expect("exists")
        .sealed_session;
    let now = Utc::now();
    store
        .set_sync_schedule(SyncSchedule {
            connection_id: connection,
            interval_seconds: 3600,
            next_run_at: now - chrono::Duration::seconds(1),
            enabled: true,
        })
        .await
        .expect("schedule");
    let scheduled = engine.poll_once(now).await.expect("poll").expect("ran");
    assert_eq!(scheduled, SyncJobStatus::NeedsUserAction);
    assert!(
        engine.challenges().waiting(connection).is_none(),
        "an unattended run must never surface a 2FA challenge"
    );
    assert_eq!(
        store
            .connection_secrets(connection)
            .await
            .expect("secrets")
            .expect("exists")
            .sealed_session,
        session_before,
        "an unattended run leaves the expired session alone"
    );

    // An MCP trigger finds the same job waiting instead of starting another.
    let via_mcp = engine
        .trigger_background_sync(requester, connection)
        .await
        .expect("trigger");
    assert_eq!(via_mcp.status, FacadeStatus::NeedsUserAction);
    assert!(
        engine.challenges().waiting(connection).is_none(),
        "MCP never surfaces a 2FA challenge either"
    );
    assert!(
        engine.poll_once(Utc::now()).await.expect("poll").is_none(),
        "a job waiting for its owner is not picked up again"
    );

    // The owner resumes it: exactly one OTP, then a successful sync.
    let resumed = engine
        .request_interactive_sync(requester, connection)
        .await
        .expect("resume");
    assert_eq!(resumed.job_id, via_mcp.job_id, "the same job is resumed");
    assert_eq!(resumed.status, FacadeStatus::Queued);

    let challenges = engine.challenges();
    let poller = tokio::spawn({
        let engine = Arc::clone(&engine);
        async move { engine.poll_once(Utc::now()).await }
    });
    let mut otp_answers = 0;
    let status = loop {
        if let Some((challenge_id, kind)) = challenges.waiting(connection) {
            assert_eq!(kind, ChallengeKind::OneTimeCode);
            engine
                .answer_challenge(
                    requester,
                    &challenge_id,
                    SecretString::new("123456".to_owned()),
                )
                .await
                .expect("answer");
            otp_answers += 1;
            continue;
        }
        if poller.is_finished() {
            break poller.await.expect("task");
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    };
    let status = status.expect("poll").expect("ran");
    assert_eq!(otp_answers, 1, "one OTP, exactly");
    assert_eq!(status, SyncJobStatus::Succeeded);

    // The triggered job was the interactive one.
    let job = engine
        .get_job(requester, &resumed.job_id)
        .await
        .expect("job");
    assert_eq!(job.status, FacadeStatus::Succeeded);

    // The visible balance is the bank's own: the opening balance absorbs the
    // booked rows the sync ingested, so nothing is counted twice.
    let expected = fake_balances();
    assert_eq!(
        visible_balances(&*store, requester.household).await,
        expected,
        "the current balance must match the bank's"
    );

    // A second sync stores nothing twice.
    let accounts = store
        .list_accounts(requester.household)
        .await
        .expect("accounts");
    assert!(!accounts.is_empty(), "the fake bank reports accounts");
    let before = transaction_count(&*store, &accounts).await;
    assert!(
        before > 0,
        "the first sync stored transactions ({} accounts, {before} rows)",
        accounts.len()
    );

    let again = engine
        .request_interactive_sync(requester, connection)
        .await
        .expect("second sync");
    assert_eq!(again.status, FacadeStatus::Queued);
    let status = engine
        .poll_once(Utc::now())
        .await
        .expect("poll")
        .expect("ran");
    assert_eq!(
        status,
        SyncJobStatus::Succeeded,
        "the saved session is reused"
    );
    assert_eq!(
        transaction_count(&*store, &accounts).await,
        before,
        "an idempotent re-sync stores nothing twice"
    );
    assert_eq!(
        visible_balances(&*store, requester.household).await,
        expected,
        "a second sync does not move the balance"
    );
}

/// The balances the fake bank's `day1` fixtures report, by account name.
fn fake_balances() -> std::collections::BTreeMap<String, i128> {
    [
        ("Jane Doe current account", 152_347),
        ("Savings book", 500_000),
        ("Securities account", 246_810),
    ]
    .into_iter()
    .map(|(name, minor)| (name.to_owned(), i128::from(minor)))
    .collect()
}

/// Opening balance plus booked transactions, per account name: what the web
/// app shows.
async fn visible_balances(
    store: &dyn Store,
    household: solde_core_domain::HouseholdId,
) -> std::collections::BTreeMap<String, i128> {
    let totals = store.booked_totals(household).await.expect("totals");
    store
        .list_accounts(household)
        .await
        .expect("accounts")
        .into_iter()
        .map(|account| {
            let opening = account
                .balance
                .map(|money| i128::from(money.amount_minor()))
                .unwrap_or(0);
            let booked = totals.get(&account.id).copied().unwrap_or(0);
            (account.name, opening + booked)
        })
        .collect()
}

/// How many rows the ledger holds across `accounts`.
async fn transaction_count(store: &dyn Store, accounts: &[solde_core_domain::Account]) -> u32 {
    let mut total = 0_u32;
    for account in accounts {
        let rows = store
            .list_transactions(account.id, 1_000)
            .await
            .expect("transactions");
        total += u32::try_from(rows.len()).unwrap_or(u32::MAX);
    }
    total
}

#[tokio::test]
async fn the_lease_is_renewed_while_a_challenge_waits() {
    let (store, requester, connection) = setup().await;
    let config = SyncConfig {
        heartbeat: Duration::from_millis(20),
        lease: Duration::from_millis(200),
        ..SyncConfig::with_worker("test-worker")
    };
    let engine = engine_with(Arc::clone(&store), config);
    submit_credentials(&engine, requester, connection).await;
    engine
        .request_interactive_sync(requester, connection)
        .await
        .expect("interactive job");

    let challenges = engine.challenges();
    let poller = tokio::spawn({
        let engine = Arc::clone(&engine);
        async move { engine.poll_once(Utc::now()).await }
    });
    // Wait for the challenge, then read the lease twice: it must move
    // forward while the job is parked on the owner's answer.
    let first = loop {
        if challenges.waiting(connection).is_some() {
            let job = store
                .active_sync_job(connection)
                .await
                .expect("active")
                .expect("running");
            break job.lease_expires_at.expect("a lease while running");
        }
        assert!(!poller.is_finished(), "the poll should be waiting");
        tokio::time::sleep(Duration::from_millis(5)).await;
    };
    tokio::time::sleep(Duration::from_millis(120)).await;
    let renewed = store
        .active_sync_job(connection)
        .await
        .expect("active")
        .expect("running")
        .lease_expires_at
        .expect("a lease while running");
    assert!(renewed > first, "the heartbeat must keep the lease alive");

    let (challenge_id, kind) = challenges.waiting(connection).expect("challenge");
    assert_eq!(kind, ChallengeKind::OneTimeCode);
    engine
        .answer_challenge(
            requester,
            &challenge_id,
            SecretString::new("123456".to_owned()),
        )
        .await
        .expect("answer");
    let status = poller.await.expect("task").expect("poll").expect("ran");
    assert_eq!(status, SyncJobStatus::Succeeded);
}

#[tokio::test]
async fn another_member_learns_nothing_about_a_connection() {
    let (store, requester, connection) = setup().await;
    let engine = engine(Arc::clone(&store));
    submit_credentials(&engine, requester, connection).await;

    let stranger = Requester {
        user: solde_core_domain::UserId::from_u128(0xbeef),
        household: requester.household,
    };
    for result in [
        engine.trigger_background_sync(stranger, connection).await,
        engine.request_interactive_sync(stranger, connection).await,
    ] {
        let error = result.expect_err("a non-owner is refused");
        assert_eq!(error.to_string(), "not found");
    }
    assert!(
        store
            .active_sync_job(connection)
            .await
            .expect("active")
            .is_none(),
        "nothing was created"
    );
}

#[tokio::test]
async fn only_an_owner_driven_job_carries_the_interactive_trigger() {
    let (store, requester, connection) = setup().await;
    let engine = engine(Arc::clone(&store));
    submit_credentials(&engine, requester, connection).await;

    engine
        .trigger_background_sync(requester, connection)
        .await
        .expect("trigger");
    let job = store
        .active_sync_job(connection)
        .await
        .expect("active")
        .expect("job");
    assert_eq!(job.trigger, SyncTriggerKind::Mcp);
    assert_eq!(job.status, SyncJobStatus::Queued);
}
