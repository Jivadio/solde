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
use solde_core_domain::{
    AccountKind, ClaimStatus, ConnectionId, Currency, Permission, Role, SyncJobStatus,
    SyncTriggerKind, TransactionStatus,
};
use solde_secrets::Vault;
use solde_services::{
    NewConnection, NewManualAccount, NewMemberInput, Store, SyncSchedule, Viewer,
};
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
    fn build(
        &self,
        connector_id: &str,
        signer: Option<std::sync::Arc<dyn solde_connector_sdk::RequestSigner>>,
    ) -> Result<BuiltConnector, ConnectorError> {
        let mut built = self.inner.build(connector_id, signer)?;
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
        if let Some(waiting) = challenges.waiting(connection) {
            assert_eq!(waiting.kind, ChallengeKind::OneTimeCode);
            engine
                .answer_challenge(
                    requester,
                    &waiting.id,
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

    // The expiry the bank announced is stored for the renewal notices
    // (the fake bank's day is 2026-04-15, good until its end).
    let announced = NaiveDate::from_ymd_opt(2026, 4, 15)
        .expect("valid date")
        .and_hms_opt(23, 59, 59)
        .expect("valid time")
        .and_utc();
    assert_eq!(
        store
            .connection_consent_expiry(connection)
            .await
            .expect("expiry"),
        Some(announced),
        "the announced consent expiry is stored in the clear"
    );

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

    let waiting = challenges.waiting(connection).expect("challenge");
    assert_eq!(waiting.kind, ChallengeKind::OneTimeCode);
    engine
        .answer_challenge(
            requester,
            &waiting.id,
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

/// A household with Alice (the account's owner) and Bob (a member whose
/// fake-bank connection reports the same IBAN), plus Alice's manual account.
struct DiscoverySetup {
    store: Arc<dyn Store>,
    engine: Arc<SyncEngine>,
    alice: Viewer,
    bob: Viewer,
    connection: ConnectionId,
    alice_account: solde_core_domain::AccountId,
}

/// The fake bank's checking-account IBAN, also used by Alice's manual account.
const SHARED_IBAN: &str = "FR76 0000 0000 0000 0000 0000 000";

fn requester_of(viewer: &Viewer) -> Requester {
    Requester {
        user: viewer.user_id(),
        household: viewer.household_id(),
    }
}

async fn discovery_setup() -> DiscoverySetup {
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
    let alice_viewer = Viewer::load(&*store, alice.id).await.expect("alice viewer");
    let invitation =
        solde_services::create_invitation(&*store, &alice_viewer, Role::Member, Utc::now())
            .await
            .expect("invite");
    let bob = solde_services::accept_invitation(
        &*store,
        invitation.token.expose(),
        NewMemberInput {
            name: "Bob Test".to_owned(),
            email: "bob@example.test".to_owned(),
            password_hash: FAKE_HASH.to_owned(),
        },
        Utc::now(),
    )
    .await
    .expect("accept");
    let bob_viewer = Viewer::load(&*store, bob.id).await.expect("bob viewer");
    let alice_account = solde_services::create_account(
        &*store,
        &alice_viewer,
        NewManualAccount {
            kind: AccountKind::Checking,
            name: "Alice current".to_owned(),
            iban: Some(SHARED_IBAN.to_owned()),
            currency: Currency::EUR,
            balance_minor: Some(0),
        },
    )
    .await
    .expect("alice account")
    .account
    .id;
    let connection = store
        .create_connection(NewConnection {
            household_id: household.id,
            owner_user_id: bob.id,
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
    let engine = engine(Arc::clone(&store));
    submit_credentials(&engine, requester_of(&bob_viewer), connection.id).await;
    DiscoverySetup {
        store,
        engine,
        alice: alice_viewer,
        bob: bob_viewer,
        connection: connection.id,
        alice_account,
    }
}

/// An interactive sync that answers the one-time code the fake bank asks for.
async fn run_interactive(
    engine: &Arc<SyncEngine>,
    requester: Requester,
    connection: ConnectionId,
) -> SyncJobStatus {
    let job = engine
        .request_interactive_sync(requester, connection)
        .await
        .expect("request");
    assert_eq!(job.status, FacadeStatus::Queued);
    let challenges = engine.challenges();
    let poller = tokio::spawn({
        let engine = Arc::clone(engine);
        async move { engine.poll_once(Utc::now()).await }
    });
    loop {
        if let Some(waiting) = challenges.waiting(connection) {
            assert_eq!(waiting.kind, ChallengeKind::OneTimeCode);
            engine
                .answer_challenge(
                    requester,
                    &waiting.id,
                    SecretString::new("123456".to_owned()),
                )
                .await
                .expect("answer");
            continue;
        }
        if poller.is_finished() {
            break poller.await.expect("task").expect("poll").expect("ran");
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// A sync that reuses the saved session (no code, no challenge).
async fn run_sync(
    engine: &Arc<SyncEngine>,
    requester: Requester,
    connection: ConnectionId,
) -> SyncJobStatus {
    engine
        .request_interactive_sync(requester, connection)
        .await
        .expect("request");
    engine
        .poll_once(Utc::now())
        .await
        .expect("poll")
        .expect("ran")
}

async fn alice_transactions(setup: &DiscoverySetup) -> Vec<solde_core_domain::Transaction> {
    setup
        .store
        .list_transactions(setup.alice_account, 1_000)
        .await
        .expect("transactions")
}

#[tokio::test]
async fn a_private_iban_waits_for_the_owner_and_then_feeds_the_account() {
    let setup = discovery_setup().await;
    let bob = requester_of(&setup.bob);

    // First sync: the fake bank's checking IBAN is Alice's private account.
    assert_eq!(
        run_interactive(&setup.engine, bob, setup.connection).await,
        SyncJobStatus::Succeeded
    );

    // One pending claim, no duplicate account, nothing written.
    let claims = solde_services::list_claims_for_requester(&*setup.store, &setup.bob)
        .await
        .expect("claims");
    assert_eq!(claims.len(), 1);
    assert_eq!(claims[0].status, ClaimStatus::Pending);
    assert_eq!(
        setup
            .store
            .accounts_with_iban(setup.alice.household_id(), SHARED_IBAN)
            .await
            .expect("holders"),
        vec![setup.alice_account]
    );
    assert!(alice_transactions(&setup).await.is_empty());
    assert!(
        !solde_services::list_accounts(&*setup.store, &setup.bob)
            .await
            .expect("bob accounts")
            .iter()
            .any(|visible| visible.account.id == setup.alice_account),
        "Bob cannot see Alice's account yet"
    );

    // Alice sees the claim on her account, with Bob's name.
    let owned = solde_services::list_claims_for_owner(&*setup.store, &setup.alice)
        .await
        .expect("owner claims");
    assert_eq!(owned.len(), 1);
    assert_eq!(owned[0].requester_name, "Bob Test");
    let claim_id = owned[0].claim.id;

    // She shares it: the next sync feeds her account.
    solde_services::accept_claim(&*setup.store, &setup.alice, claim_id, Permission::Read)
        .await
        .expect("accept");
    assert_eq!(
        run_sync(&setup.engine, bob, setup.connection).await,
        SyncJobStatus::Succeeded
    );
    let ingested = alice_transactions(&setup).await;
    assert!(
        !ingested.is_empty(),
        "the accepted source feeds the account"
    );
    assert!(
        solde_services::list_accounts(&*setup.store, &setup.bob)
            .await
            .expect("bob accounts")
            .iter()
            .any(|visible| visible.account.id == setup.alice_account),
        "Bob now sees the shared account"
    );

    // A second sync stores nothing twice.
    let before = ingested.len();
    assert_eq!(
        run_sync(&setup.engine, bob, setup.connection).await,
        SyncJobStatus::Succeeded
    );
    assert_eq!(alice_transactions(&setup).await.len(), before);
}

#[tokio::test]
async fn a_refusal_is_durable_until_the_owner_shares() {
    let setup = discovery_setup().await;
    let bob = requester_of(&setup.bob);
    assert_eq!(
        run_interactive(&setup.engine, bob, setup.connection).await,
        SyncJobStatus::Succeeded
    );
    let claims = solde_services::list_claims_for_requester(&*setup.store, &setup.bob)
        .await
        .expect("claims");
    let claim_id = claims[0].id;
    solde_services::refuse_claim(&*setup.store, &setup.alice, claim_id)
        .await
        .expect("refuse");

    // Later syncs keep ignoring the IBAN: no claim is re-created and nothing
    // is written.
    for _ in 0..2 {
        assert_eq!(
            run_sync(&setup.engine, bob, setup.connection).await,
            SyncJobStatus::Succeeded
        );
        let claims = solde_services::list_claims_for_requester(&*setup.store, &setup.bob)
            .await
            .expect("claims");
        assert_eq!(claims.len(), 1);
        assert_eq!(claims[0].status, ClaimStatus::Refused);
        assert!(alice_transactions(&setup).await.is_empty());
        assert_eq!(
            setup
                .store
                .accounts_with_iban(setup.alice.household_id(), SHARED_IBAN)
                .await
                .expect("holders"),
            vec![setup.alice_account]
        );
    }

    // A plain share still activates the quarantined source.
    solde_services::share_account(
        &*setup.store,
        &setup.alice,
        setup.alice_account,
        setup.bob.user_id(),
        Permission::Read,
    )
    .await
    .expect("share");
    assert_eq!(
        run_sync(&setup.engine, bob, setup.connection).await,
        SyncJobStatus::Succeeded
    );
    assert!(
        !alice_transactions(&setup).await.is_empty(),
        "the shared source feeds the account"
    );
}

#[tokio::test]
async fn an_ambiguous_iban_is_skipped_without_failing_the_job() {
    let setup = discovery_setup().await;
    // Carol, another member, also holds a private account with the same IBAN:
    // the bank account cannot be matched safely any more.
    let invitation =
        solde_services::create_invitation(&*setup.store, &setup.alice, Role::Member, Utc::now())
            .await
            .expect("invite");
    let carol = solde_services::accept_invitation(
        &*setup.store,
        invitation.token.expose(),
        NewMemberInput {
            name: "Carol Test".to_owned(),
            email: "carol@example.test".to_owned(),
            password_hash: FAKE_HASH.to_owned(),
        },
        Utc::now(),
    )
    .await
    .expect("carol");
    let carol = Viewer::load(&*setup.store, carol.id)
        .await
        .expect("carol viewer");
    solde_services::create_account(
        &*setup.store,
        &carol,
        NewManualAccount {
            kind: AccountKind::Checking,
            name: "Carol current".to_owned(),
            iban: Some(SHARED_IBAN.to_owned()),
            currency: Currency::EUR,
            balance_minor: Some(0),
        },
    )
    .await
    .expect("carol account");
    assert_eq!(
        setup
            .store
            .accounts_with_iban(setup.alice.household_id(), SHARED_IBAN)
            .await
            .expect("holders")
            .len(),
        2
    );

    let bob = requester_of(&setup.bob);
    assert_eq!(
        run_interactive(&setup.engine, bob, setup.connection).await,
        SyncJobStatus::Succeeded,
        "an ambiguous account does not fail the whole job"
    );
    assert_eq!(
        setup
            .store
            .accounts_with_iban(setup.alice.household_id(), SHARED_IBAN)
            .await
            .expect("holders")
            .len(),
        2,
        "no account was created for the ambiguous IBAN"
    );
    assert!(alice_transactions(&setup).await.is_empty());
    assert!(
        solde_services::list_claims_for_requester(&*setup.store, &setup.bob)
            .await
            .expect("claims")
            .is_empty(),
        "no claim was recorded against either private account"
    );
}

#[tokio::test]
async fn deleting_the_target_cancels_the_claim_and_the_next_sync_starts_over() {
    let setup = discovery_setup().await;
    let bob = requester_of(&setup.bob);
    assert_eq!(
        run_interactive(&setup.engine, bob, setup.connection).await,
        SyncJobStatus::Succeeded
    );
    assert_eq!(
        solde_services::list_claims_for_requester(&*setup.store, &setup.bob)
            .await
            .expect("claims")[0]
            .status,
        ClaimStatus::Pending
    );

    solde_services::delete_account(&*setup.store, &setup.alice, setup.alice_account)
        .await
        .expect("delete");
    let claims = solde_services::list_claims_for_requester(&*setup.store, &setup.bob)
        .await
        .expect("claims");
    assert_eq!(claims[0].status, ClaimStatus::Cancelled);
    assert!(
        solde_services::list_claims_for_owner(&*setup.store, &setup.alice)
            .await
            .expect("owner")
            .is_empty(),
        "a cancelled claim has nothing to decide"
    );

    // No private account matches any more: Bob gets his own account instead
    // of being stuck on a claim forever.
    assert_eq!(
        run_sync(&setup.engine, bob, setup.connection).await,
        SyncJobStatus::Succeeded
    );
    let holders = setup
        .store
        .accounts_with_iban(setup.alice.household_id(), SHARED_IBAN)
        .await
        .expect("holders");
    assert_eq!(holders.len(), 1);
    assert_ne!(holders[0], setup.alice_account);
    let claims = solde_services::list_claims_for_requester(&*setup.store, &setup.bob)
        .await
        .expect("claims");
    assert_eq!(claims[0].status, ClaimStatus::Cancelled);
}

#[tokio::test]
async fn a_second_source_imports_no_duplicate_after_the_share() {
    // Alice and Bob each own a fake-bank connection reporting the same
    // account. Alice syncs first, then shares Bob's claim: his first fetch
    // must add no duplicate of the rows she already stored.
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
    let alice_viewer = Viewer::load(&*store, alice.id).await.expect("alice viewer");
    let invitation =
        solde_services::create_invitation(&*store, &alice_viewer, Role::Member, Utc::now())
            .await
            .expect("invite");
    let bob = solde_services::accept_invitation(
        &*store,
        invitation.token.expose(),
        NewMemberInput {
            name: "Bob Test".to_owned(),
            email: "bob@example.test".to_owned(),
            password_hash: FAKE_HASH.to_owned(),
        },
        Utc::now(),
    )
    .await
    .expect("accept");
    let bob_viewer = Viewer::load(&*store, bob.id).await.expect("bob viewer");

    let connection_for = |owner: solde_core_domain::UserId| {
        let store = Arc::clone(&store);
        async move {
            let connection = store
                .create_connection(NewConnection {
                    household_id: household.id,
                    owner_user_id: owner,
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
            connection.id
        }
    };
    let alice_connection = connection_for(alice.id).await;
    let bob_connection = connection_for(bob.id).await;
    let engine = engine(Arc::clone(&store));
    submit_credentials(&engine, requester_of(&alice_viewer), alice_connection).await;
    submit_credentials(&engine, requester_of(&bob_viewer), bob_connection).await;

    assert_eq!(
        run_interactive(&engine, requester_of(&alice_viewer), alice_connection).await,
        SyncJobStatus::Succeeded
    );
    let alice_account = store
        .accounts_with_iban(household.id, SHARED_IBAN)
        .await
        .expect("holders")[0];
    let booked = |rows: &[solde_core_domain::Transaction]| {
        rows.iter()
            .filter(|row| row.status == TransactionStatus::Booked)
            .count()
    };
    let before = store
        .list_transactions(alice_account, 1_000)
        .await
        .expect("transactions");
    let before_booked = booked(&before);
    assert!(before_booked > 0, "Alice's first sync stored the bank rows");

    assert_eq!(
        run_interactive(&engine, requester_of(&bob_viewer), bob_connection).await,
        SyncJobStatus::Succeeded
    );
    let claims = solde_services::list_claims_for_requester(&*store, &bob_viewer)
        .await
        .expect("claims");
    assert_eq!(claims.len(), 1);
    assert_eq!(claims[0].status, ClaimStatus::Pending);
    solde_services::accept_claim(&*store, &alice_viewer, claims[0].id, Permission::Read)
        .await
        .expect("accept");

    assert_eq!(
        run_sync(&engine, requester_of(&bob_viewer), bob_connection).await,
        SyncJobStatus::Succeeded
    );
    let after = store
        .list_transactions(alice_account, 1_000)
        .await
        .expect("transactions");
    assert_eq!(
        booked(&after),
        before_booked,
        "the same bank ids are never stored twice"
    );
    // Id-less pending rows are replaced per connection: each source may keep
    // one until the bank books it under an id (documented limitation).
    assert!(
        after
            .iter()
            .filter(|row| row.status == TransactionStatus::Pending)
            .count()
            <= 2
    );
}
