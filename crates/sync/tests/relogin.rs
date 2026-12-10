// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unattended re-login on a trusted device (ADR-0005), end to end through the
//! engine, with Fake Bank replaying its `relogin*` fixtures offline.
//!
//! Every scenario starts from a connection whose saved session comes from a
//! device the bank trusts, and that the bank no longer accepts (`401` on the
//! session check). Only a scheduled job of a connection whose owner opted in
//! may then send the password, once, and only when the bank announces the
//! password alone.

use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex};

use chrono::Utc;
use solde_connector_fake_bank::FakeBank;
use solde_connector_sdk::http::{HttpClient, Method, RequestSummary};
use solde_connector_sdk::testkit::{CANARY, assert_no_canary, block_on, capture_logs, replay_env};
use solde_connector_sdk::{Clock, ConnectorError, ConnectorManifest, NaiveDate, RequestSigner};
use solde_core_domain::{ConnectionId, SyncJobStatus, SyncTriggerKind};
use solde_secrets::{Sealed, Vault};
use solde_services::{
    NewConnection, NewMemberInput, NewSyncJob, ReloginMarker, Store, SyncSchedule,
};
use solde_sync::{BuiltConnector, ConnectorSource, MasterKey, SyncConfig, SyncEngine};
use solde_sync_facade::{
    ConnectionDirectory, CredentialInput, CredentialIntake, FacadeError, Requester, SecretString,
    SourceKind, SyncTrigger,
};

const FAKE_HASH: &str = "$argon2id$v=19$m=19456,t=2,p=1$ZmFrZXNhbHQ$ZmFrZWhhc2hmb3J0ZXN0cw";

/// A saved session from the trusted device `device-0001`. The fixture clock
/// does not consider it expired, so the connector asks the bank, which says
/// it was revoked in every `relogin` scenario.
const TRUSTED_SESSION: &[u8] =
    br#"{"token":"tok-fake-saved","valid_until":"2026-04-15","device_id":"device-0001"}"#;

/// The same, from before the bank trusted the device.
const UNTRUSTED_SESSION: &[u8] = br#"{"token":"tok-fake-saved","valid_until":"2026-04-15"}"#;

/// A fake password, different on every call: no literal credentials in the
/// code (the fixtures never hash a body, so any value logs in).
fn fake_password() -> String {
    uuid::Uuid::now_v7().to_string()
}

/// The password of every connection the tests set up.
static PASSWORD: LazyLock<String> = LazyLock::new(fake_password);

fn today() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 1, 15).expect("valid date")
}

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../connectors/fake-bank/fixtures")
}

/// Fake Bank replaying `day1` then the scenario's overlays; it keeps every
/// HTTP client it built, so a test can read what each run sent.
struct ReloginBank {
    scenarios: Vec<&'static str>,
    clients: Mutex<Vec<HttpClient>>,
}

impl ReloginBank {
    fn new(scenarios: &[&'static str]) -> Arc<Self> {
        let mut all = vec!["day1"];
        all.extend_from_slice(scenarios);
        Arc::new(Self {
            scenarios: all,
            clients: Mutex::new(Vec::new()),
        })
    }

    /// Every request the bank received, across runs.
    fn requests(&self) -> Vec<RequestSummary> {
        self.clients
            .lock()
            .expect("lock")
            .iter()
            .flat_map(HttpClient::requests)
            .collect()
    }

    fn password_submits(&self) -> usize {
        self.requests()
            .iter()
            .filter(|r| r.method == Method::Post && r.path == "/api/login/device")
            .count()
    }
}

impl ConnectorSource for ReloginBank {
    fn build(
        &self,
        connector_id: &str,
        _signer: Option<Arc<dyn RequestSigner>>,
    ) -> Result<BuiltConnector, ConnectorError> {
        if connector_id != solde_connector_fake_bank::ID {
            return Err(ConnectorError::Unsupported);
        }
        let dirs: Vec<PathBuf> = self.scenarios.iter().map(|s| fixtures().join(s)).collect();
        let (env, http) = replay_env(&dirs, today());
        self.clients.lock().expect("lock").push(http);
        Ok(BuiltConnector {
            connector: Box::new(FakeBank::new(env)?),
            clock: Clock::fixed(today()),
        })
    }

    fn manifest(&self, connector_id: &str) -> Option<ConnectorManifest> {
        if connector_id == solde_connector_fake_bank::ID {
            return Some(solde_connector_fake_bank::manifest());
        }
        solde_sync::RegistryConnectors::new().manifest(connector_id)
    }
}

/// An obviously fake master key: `start..start + 32` in base64.
fn fake_key(start: u8) -> MasterKey {
    use base64::Engine as _;
    let bytes: Vec<u8> = (start..start + 32).collect();
    MasterKey::from_base64(&base64::engine::general_purpose::STANDARD.encode(bytes))
        .expect("valid key")
}

fn seal(vault: &Vault, connection: ConnectionId, domain: &[u8], plaintext: &[u8]) -> String {
    let sealed = vault
        .seal(connection.to_string().as_bytes(), domain, 1, plaintext)
        .expect("seal");
    serde_json::to_string(&sealed).expect("serialize")
}

fn open(vault: &Vault, connection: ConnectionId, domain: &[u8], sealed: &str) -> Option<Vec<u8>> {
    let parsed: Sealed = serde_json::from_str(sealed).expect("envelope");
    vault
        .unseal(&parsed, connection.to_string().as_bytes(), domain, 1)
        .ok()
        .map(|bytes| bytes.to_vec())
}

struct Fixture {
    store: Arc<dyn Store>,
    engine: Arc<SyncEngine>,
    bank: Arc<ReloginBank>,
    alice: Requester,
    bob: Requester,
    connection: ConnectionId,
}

/// Alice owns a Fake Bank connection with credentials and a saved session.
async fn setup_with(scenarios: &[&'static str], session: &[u8], password: &str) -> Fixture {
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
            connector_id: solde_connector_fake_bank::ID.to_owned(),
            sealed_credentials: "placeholder".to_owned(),
            sealed_session: None,
        })
        .await
        .expect("connection");
    let bank = ReloginBank::new(scenarios);
    let key = fake_key(0);
    let engine = Arc::new(SyncEngine::new(
        Arc::clone(&store),
        &key,
        1,
        Arc::clone(&bank) as Arc<dyn ConnectorSource>,
        SyncConfig::with_worker("test-worker"),
    ));
    let alice = Requester {
        user: alice.id,
        household: household.id,
    };
    submit(&engine, alice, connection.id, password).await;
    store
        .set_connection_session(
            connection.id,
            Some(seal(
                &Vault::new(&key, 1),
                connection.id,
                b"session",
                session,
            )),
        )
        .await
        .expect("session");
    Fixture {
        store,
        engine,
        bank,
        alice,
        // Another member, who owns none of this.
        bob: Requester {
            user: solde_core_domain::UserId::from_u128(0xbad),
            household: household.id,
        },
        connection: connection.id,
    }
}

async fn setup(scenarios: &[&'static str]) -> Fixture {
    setup_with(scenarios, TRUSTED_SESSION, &PASSWORD).await
}

async fn submit(engine: &SyncEngine, owner: Requester, connection: ConnectionId, password: &str) {
    let credential = serde_json::json!({ "username": "jane.doe", "password": password });
    engine
        .submit_credential(
            owner,
            CredentialInput {
                connection,
                credential: SecretString::new(credential.to_string()),
            },
        )
        .await
        .expect("credentials");
}

/// Makes the connection's schedule due, then runs one scheduler tick.
async fn scheduled_sync(fixture: &Fixture) -> SyncJobStatus {
    let now = Utc::now();
    fixture
        .store
        .set_sync_schedule(SyncSchedule {
            connection_id: fixture.connection,
            interval_seconds: 3600,
            next_run_at: now - chrono::Duration::seconds(1),
            enabled: true,
        })
        .await
        .expect("schedule");
    fixture
        .engine
        .poll_once(now)
        .await
        .expect("poll")
        .expect("a job ran")
}

async fn opt_in(fixture: &Fixture) {
    fixture
        .engine
        .set_unattended_relogin(fixture.alice, fixture.connection, true)
        .await
        .expect("opt in");
}

async fn relogin_on(fixture: &Fixture) -> bool {
    fixture
        .engine
        .unattended_relogin_enabled(fixture.alice, fixture.connection)
        .await
        .expect("flag")
}

async fn latest_marker(fixture: &Fixture) -> Option<ReloginMarker> {
    fixture
        .store
        .latest_sync_job(fixture.connection)
        .await
        .expect("job")
        .expect("exists")
        .relogin
}

fn get(path: &str) -> RequestSummary {
    RequestSummary {
        method: Method::Get,
        path: path.to_owned(),
    }
}

fn post(path: &str) -> RequestSummary {
    RequestSummary {
        method: Method::Post,
        path: path.to_owned(),
    }
}

#[tokio::test]
async fn an_expired_session_logs_in_again_with_the_password_only() {
    let fixture = setup(&["relogin"]).await;
    opt_in(&fixture).await;
    assert!(relogin_on(&fixture).await);
    let saved = fixture
        .store
        .connection_secrets(fixture.connection)
        .await
        .expect("secrets")
        .expect("exists")
        .sealed_session;

    assert_eq!(scheduled_sync(&fixture).await, SyncJobStatus::Succeeded);
    let requests = fixture.bank.requests();
    assert_eq!(
        requests[..3],
        [
            get("/api/session"),
            get("/api/login/next-step"),
            post("/api/login/device"),
        ]
    );
    assert!(
        requests.contains(&get("/api/accounts")),
        "the data was synced"
    );
    assert!(
        !requests.contains(&post("/api/login")),
        "never the SMS login"
    );
    assert_eq!(fixture.bank.password_submits(), 1);
    assert!(
        fixture
            .engine
            .challenges()
            .waiting(fixture.connection)
            .is_none()
    );
    assert_eq!(latest_marker(&fixture).await, Some(ReloginMarker::Accepted));
    assert!(relogin_on(&fixture).await, "a success keeps re-login on");
    let renewed = fixture
        .store
        .connection_secrets(fixture.connection)
        .await
        .expect("secrets")
        .expect("exists")
        .sealed_session;
    assert_ne!(renewed, saved, "the new session is saved");
    assert!(
        !fixture
            .store
            .list_accounts(fixture.alice.household)
            .await
            .expect("accounts")
            .is_empty()
    );
}

#[tokio::test]
async fn a_second_factor_announced_stops_before_the_password() {
    let fixture = setup(&["relogin", "relogin-second-factor"]).await;
    opt_in(&fixture).await;
    assert_eq!(
        scheduled_sync(&fixture).await,
        SyncJobStatus::NeedsUserAction
    );
    assert_eq!(
        fixture.bank.requests(),
        [get("/api/session"), get("/api/login/next-step")]
    );
    assert_eq!(fixture.bank.password_submits(), 0);
    assert_eq!(latest_marker(&fixture).await, None);
    assert!(
        relogin_on(&fixture).await,
        "nothing was spent: re-login stays on for after the owner's sync"
    );
}

#[tokio::test]
async fn without_the_opt_in_nothing_but_the_session_check_is_sent() {
    let fixture = setup(&["relogin"]).await;
    assert!(!relogin_on(&fixture).await, "off by default");
    assert_eq!(
        scheduled_sync(&fixture).await,
        SyncJobStatus::NeedsUserAction
    );
    assert_eq!(fixture.bank.requests(), [get("/api/session")]);

    // Turned on, then off again: the secret is gone.
    opt_in(&fixture).await;
    fixture
        .engine
        .set_unattended_relogin(fixture.alice, fixture.connection, false)
        .await
        .expect("opt out");
    assert!(!relogin_on(&fixture).await);
    let secrets = fixture
        .store
        .connection_secrets(fixture.connection)
        .await
        .expect("secrets")
        .expect("exists");
    assert!(
        secrets.sealed_relogin.is_none(),
        "erased, not kept unreadable"
    );
}

#[tokio::test]
async fn an_mcp_sync_never_uses_the_password() {
    let fixture = setup(&["relogin"]).await;
    opt_in(&fixture).await;
    fixture
        .engine
        .trigger_background_sync(fixture.alice, fixture.connection)
        .await
        .expect("trigger");
    let status = fixture
        .engine
        .poll_once(Utc::now())
        .await
        .expect("poll")
        .expect("ran");
    assert_eq!(status, SyncJobStatus::NeedsUserAction);
    assert_eq!(fixture.bank.requests(), [get("/api/session")]);
    assert!(relogin_on(&fixture).await);
}

#[tokio::test]
async fn an_untrusted_device_sends_no_login() {
    let fixture = setup_with(&["relogin"], UNTRUSTED_SESSION, &PASSWORD).await;
    opt_in(&fixture).await;
    assert_eq!(
        scheduled_sync(&fixture).await,
        SyncJobStatus::NeedsUserAction
    );
    assert_eq!(fixture.bank.requests(), [get("/api/session")]);
}

#[tokio::test]
async fn a_second_factor_after_the_password_switches_re_login_off() {
    let fixture = setup(&["relogin", "relogin-after-password"]).await;
    opt_in(&fixture).await;
    assert_eq!(
        scheduled_sync(&fixture).await,
        SyncJobStatus::NeedsUserAction
    );
    assert_eq!(fixture.bank.password_submits(), 1);
    assert_eq!(fixture.bank.requests().len(), 3, "nothing answered after");
    assert_eq!(latest_marker(&fixture).await, Some(ReloginMarker::Sent));
    assert!(!relogin_on(&fixture).await, "switched off and erased");
}

#[tokio::test]
async fn a_refused_password_fails_and_switches_re_login_off() {
    let fixture = setup(&["relogin", "relogin-refused"]).await;
    opt_in(&fixture).await;
    assert_eq!(scheduled_sync(&fixture).await, SyncJobStatus::Failed);
    assert_eq!(fixture.bank.password_submits(), 1);
    assert!(!relogin_on(&fixture).await);
}

#[tokio::test]
async fn an_unrecognised_answer_ends_the_job_without_retry() {
    let fixture = setup(&["relogin", "relogin-unknown-answer"]).await;
    opt_in(&fixture).await;
    assert_eq!(scheduled_sync(&fixture).await, SyncJobStatus::Failed);
    assert_eq!(fixture.bank.password_submits(), 1);
    assert!(!relogin_on(&fixture).await);
    // Nothing is queued again: the attempt is spent.
    assert!(
        fixture
            .store
            .active_sync_job(fixture.connection)
            .await
            .expect("active")
            .is_none()
    );
}

/// A job claimed, marked "password sent", and lost (a crash, a lease that
/// expired) before any success was recorded.
async fn reclaimed_job(fixture: &Fixture, marker: &[ReloginMarker]) {
    let job = fixture
        .store
        .ensure_sync_job(NewSyncJob {
            connection_id: fixture.connection,
            household_id: fixture.alice.household,
            requested_by: None,
            trigger: SyncTriggerKind::Scheduled,
        })
        .await
        .expect("job");
    let past = Utc::now() - chrono::Duration::minutes(10);
    let lease = fixture
        .store
        .claim_due_sync_job("crashed-worker", past, past + chrono::Duration::seconds(30))
        .await
        .expect("claim")
        .expect("due");
    assert_eq!(lease.job.id, job.id);
    for marker in marker {
        assert!(
            fixture
                .store
                .mark_sync_job_relogin(&lease, *marker)
                .await
                .expect("marker")
        );
    }
}

#[tokio::test]
async fn a_reclaimed_job_with_an_unconfirmed_submit_fails_closed() {
    let fixture = setup(&["relogin"]).await;
    opt_in(&fixture).await;
    reclaimed_job(&fixture, &[ReloginMarker::Sent]).await;
    let status = fixture
        .engine
        .poll_once(Utc::now())
        .await
        .expect("poll")
        .expect("reclaimed");
    assert_eq!(status, SyncJobStatus::Failed);
    assert_eq!(
        fixture.bank.password_submits(),
        0,
        "never a second password"
    );
    assert!(!relogin_on(&fixture).await, "the attempt counts as spent");
}

#[tokio::test]
async fn a_reclaimed_job_after_an_accepted_submit_sends_no_second_password() {
    let fixture = setup(&["relogin"]).await;
    opt_in(&fixture).await;
    reclaimed_job(&fixture, &[ReloginMarker::Sent, ReloginMarker::Accepted]).await;
    let status = fixture
        .engine
        .poll_once(Utc::now())
        .await
        .expect("poll")
        .expect("reclaimed");
    // The session the lost run opened was never saved: the job waits for
    // the owner instead of logging in again.
    assert_eq!(status, SyncJobStatus::NeedsUserAction);
    assert_eq!(fixture.bank.password_submits(), 0);
    assert_eq!(fixture.bank.requests(), [get("/api/session")]);
    assert!(relogin_on(&fixture).await);
}

#[tokio::test]
async fn replacing_the_credential_switching_source_or_deleting_erases_it() {
    let fixture = setup(&["relogin"]).await;

    opt_in(&fixture).await;
    submit(
        &fixture.engine,
        fixture.alice,
        fixture.connection,
        &fake_password(),
    )
    .await;
    assert!(
        !relogin_on(&fixture).await,
        "a new credential needs a new opt-in"
    );

    opt_in(&fixture).await;
    fixture
        .store
        .create_connection(NewConnection {
            household_id: fixture.alice.household,
            owner_user_id: fixture.alice.user,
            connector_id: solde_sync::source::ENABLE_BANKING_CONNECTOR_ID.to_owned(),
            sealed_credentials: "sealed-fake".to_owned(),
            sealed_session: None,
        })
        .await
        .expect("enable banking connection");
    fixture
        .engine
        .choose_source(fixture.alice, fixture.connection, SourceKind::EnableBanking)
        .await
        .expect("switch");
    assert!(!relogin_on(&fixture).await, "the direct source is inactive");
    assert_eq!(
        fixture
            .engine
            .set_unattended_relogin(fixture.alice, fixture.connection, true)
            .await,
        Err(FacadeError::Conflict),
        "no opt-in on an inactive source"
    );
    fixture
        .engine
        .choose_source(fixture.alice, fixture.connection, SourceKind::Direct)
        .await
        .expect("switch back");
    assert!(
        !relogin_on(&fixture).await,
        "switching back needs a new opt-in"
    );

    opt_in(&fixture).await;
    assert!(
        fixture
            .store
            .delete_connection(fixture.alice.user, fixture.connection)
            .await
            .expect("delete")
    );
    assert!(
        fixture
            .store
            .connection_secrets(fixture.connection)
            .await
            .expect("secrets")
            .is_none()
    );
}

#[tokio::test]
async fn only_the_owner_opts_in_and_only_for_a_declaring_connector() {
    let fixture = setup(&["relogin"]).await;
    assert_eq!(
        fixture
            .engine
            .set_unattended_relogin(fixture.bob, fixture.connection, true)
            .await,
        Err(FacadeError::NotFound)
    );
    assert_eq!(
        fixture
            .engine
            .unattended_relogin_enabled(fixture.bob, fixture.connection)
            .await,
        Err(FacadeError::NotFound)
    );
    let aggregator = fixture
        .store
        .create_connection(NewConnection {
            household_id: fixture.alice.household,
            owner_user_id: fixture.alice.user,
            connector_id: solde_sync::source::ENABLE_BANKING_CONNECTOR_ID.to_owned(),
            sealed_credentials: "sealed-fake".to_owned(),
            sealed_session: None,
        })
        .await
        .expect("enable banking connection");
    assert_eq!(
        fixture
            .engine
            .set_unattended_relogin(fixture.alice, aggregator.id, true)
            .await,
        Err(FacadeError::Invalid),
        "Enable Banking does not declare the capability"
    );
}

#[tokio::test]
async fn the_secret_has_its_own_domain_and_survives_a_key_rotation() {
    let fixture = setup(&["relogin"]).await;
    opt_in(&fixture).await;
    let secrets = fixture
        .store
        .connection_secrets(fixture.connection)
        .await
        .expect("secrets")
        .expect("exists");
    let sealed = secrets.sealed_relogin.expect("sealed");
    let old_vault = Vault::new(&fake_key(0), 1);
    let plain = open(&old_vault, fixture.connection, b"relogin", &sealed).expect("opens");
    let fields: serde_json::Value = serde_json::from_slice(&plain).expect("json");
    assert_eq!(fields["username"], "jane.doe");
    assert_eq!(fields["password"].as_str(), Some(PASSWORD.as_str()));
    assert!(!String::from_utf8_lossy(sealed.as_bytes()).contains(PASSWORD.as_str()));
    for other in [b"credentials".as_slice(), b"session", b"application"] {
        assert!(
            open(&old_vault, fixture.connection, other, &sealed).is_none(),
            "a re-login blob never opens as another kind"
        );
    }
    assert!(
        open(
            &old_vault,
            fixture.connection,
            b"relogin",
            &secrets.sealed_credentials
        )
        .is_none(),
        "and the credentials never open as a re-login blob"
    );

    // ADR-0002 rotation: rotate, re-seal every row that needs it (the
    // re-login one included), drop the previous key.
    let mut vault = Vault::new(&fake_key(0), 1);
    vault.rotate(&fake_key(100), 2).expect("rotate");
    let reseal = |sealed: &str, domain: &[u8]| -> String {
        let parsed: Sealed = serde_json::from_str(sealed).expect("envelope");
        assert!(vault.needs_reseal(&parsed));
        let resealed = vault
            .reseal(
                &parsed,
                fixture.connection.to_string().as_bytes(),
                domain,
                1,
            )
            .expect("reseal");
        serde_json::to_string(&resealed).expect("serialize")
    };
    let all = fixture
        .store
        .connection_secrets(fixture.connection)
        .await
        .expect("secrets")
        .expect("exists");
    let relogin = reseal(&sealed, b"relogin");
    let session = reseal(all.sealed_session.as_deref().expect("session"), b"session");
    let credentials = reseal(&all.sealed_credentials, b"credentials");
    fixture
        .store
        .set_connection_credentials(fixture.connection, credentials)
        .await
        .expect("credentials");
    // Written after the credentials, which erase it in the same write.
    fixture
        .store
        .set_connection_relogin(fixture.connection, Some(relogin))
        .await
        .expect("relogin");
    fixture
        .store
        .set_connection_session(fixture.connection, Some(session))
        .await
        .expect("session");
    vault.drop_previous();

    // An engine holding only the new key re-logs in.
    let engine = Arc::new(SyncEngine::new(
        Arc::clone(&fixture.store),
        &fake_key(100),
        2,
        Arc::clone(&fixture.bank) as Arc<dyn ConnectorSource>,
        SyncConfig::with_worker("rotated-worker"),
    ));
    let rotated = Fixture {
        engine,
        store: Arc::clone(&fixture.store),
        bank: Arc::clone(&fixture.bank),
        ..fixture
    };
    assert!(relogin_on(&rotated).await);
    assert_eq!(scheduled_sync(&rotated).await, SyncJobStatus::Succeeded);
    assert_eq!(rotated.bank.password_submits(), 1);
}

#[test]
fn the_password_never_reaches_the_logs() {
    let password = format!("password-{CANARY}");
    let (statuses, logs) = capture_logs(|| {
        block_on(async {
            let mut statuses = Vec::new();
            for scenarios in [
                &["relogin"][..],
                &["relogin", "relogin-refused"][..],
                &["relogin", "relogin-unknown-answer"][..],
            ] {
                let fixture = setup_with(scenarios, TRUSTED_SESSION, &password).await;
                opt_in(&fixture).await;
                statuses.push(scheduled_sync(&fixture).await);
            }
            statuses
        })
    });
    assert_eq!(
        statuses,
        [
            SyncJobStatus::Succeeded,
            SyncJobStatus::Failed,
            SyncJobStatus::Failed
        ]
    );
    assert!(logs.contains("unattended re-login"), "{logs}");
    assert_no_canary(&logs, "logs");
}
