// SPDX-License-Identifier: AGPL-3.0-or-later
//! The connection facade on top of the engine: creating a connection seals
//! its credential and schedules it, and the persisted source choice follows
//! ADR-0001 (a broken direct connector gives one proposal and never switches
//! by itself; only the owner's request does, and then the direct connection
//! imports nothing).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use chrono::Utc;
use solde_connector_sdk::{
    BankConnector, Capabilities, Clock, ConnectorError, ConnectorManifest, CredentialField,
    LoginContext, LoginOutcome, NaiveDate, RemoteAccount, RemoteAccountId, RemoteTransaction,
    RequestSigner, SessionBlob, Stability, async_trait,
};
use solde_core_domain::{ConnectionId, SyncJobStatus};
use solde_secrets::{Sealed, Vault};
use solde_services::{NewConnection, NewMemberInput, Store, SyncSchedule};
use solde_sync::{BuiltConnector, ConnectorSource, MasterKey, SyncConfig, SyncEngine};
use solde_sync_facade::{
    ConnectionDirectory, CredentialInput, CredentialIntake, EnableBankingOffer, FacadeError,
    NewApplicationInput, NewConnectionInput, Requester, SecretString, SourceChoiceError,
    SourceKind, SyncEvent, SyncTrigger,
};

const FAKE_HASH: &str = "$argon2id$v=19$m=19456,t=2,p=1$ZmFrZXNhbHQ$ZmFrZWhhc2hmb3J0ZXN0cw";
const CONNECTOR: &str = "test-direct";

/// A direct connector that works, or reports itself broken, on demand. It
/// counts its calls: a call while its bank is on Enable Banking would be an
/// import from the wrong source.
#[derive(Default)]
struct Switchable {
    broken: AtomicBool,
    calls: AtomicUsize,
}

fn manifest() -> ConnectorManifest {
    ConnectorManifest {
        id: CONNECTOR,
        display_name: "Test bank",
        capabilities: Capabilities::none().with_accounts(),
        credential_fields: vec![
            CredentialField::secret("password", "Password"),
            CredentialField::text("account", "Account").optional(),
        ],
        setup_flow: "generic",
        stability: Stability::Experimental,
    }
}

struct Instance(Arc<Switchable>);

#[async_trait]
impl BankConnector for Instance {
    fn manifest(&self) -> ConnectorManifest {
        manifest()
    }

    async fn login(
        &self,
        _ctx: &LoginContext<'_>,
        _prev: Option<SessionBlob>,
    ) -> Result<LoginOutcome, ConnectorError> {
        self.0.calls.fetch_add(1, Ordering::SeqCst);
        Ok(LoginOutcome::new(SessionBlob::new(
            b"test-session".to_vec(),
        )))
    }

    async fn accounts(&self, _s: &SessionBlob) -> Result<Vec<RemoteAccount>, ConnectorError> {
        if self.0.broken.load(Ordering::SeqCst) {
            Err(ConnectorError::broken("unexpected JSON response"))
        } else {
            Ok(Vec::new())
        }
    }

    async fn transactions(
        &self,
        _s: &SessionBlob,
        _account: &RemoteAccountId,
        _since: NaiveDate,
    ) -> Result<Vec<RemoteTransaction>, ConnectorError> {
        Ok(Vec::new())
    }
}

struct Source(Arc<Switchable>);

impl ConnectorSource for Source {
    fn build(
        &self,
        connector_id: &str,
        _signer: Option<Arc<dyn RequestSigner>>,
    ) -> Result<BuiltConnector, ConnectorError> {
        if connector_id != CONNECTOR {
            return Err(ConnectorError::Unsupported);
        }
        Ok(BuiltConnector {
            connector: Box::new(Instance(Arc::clone(&self.0))),
            clock: Clock::fixed(NaiveDate::from_ymd_opt(2026, 1, 15).expect("valid date")),
        })
    }

    fn manifest(&self, connector_id: &str) -> Option<ConnectorManifest> {
        (connector_id == CONNECTOR).then(manifest)
    }

    fn manifests(&self) -> Vec<ConnectorManifest> {
        vec![manifest()]
    }
}

fn fake_key() -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode((0u8..32).collect::<Vec<u8>>())
}

async fn setup() -> (Arc<dyn Store>, Arc<SyncEngine>, Arc<Switchable>, Requester) {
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
    let bank = Arc::new(Switchable::default());
    let key = MasterKey::from_base64(&fake_key()).expect("valid key");
    let engine = Arc::new(SyncEngine::new(
        Arc::clone(&store),
        &key,
        1,
        Arc::new(Source(Arc::clone(&bank))),
        SyncConfig::with_worker("test-worker"),
    ));
    (
        store,
        engine,
        bank,
        Requester {
            user: alice.id,
            household: household.id,
        },
    )
}

async fn create(engine: &SyncEngine, requester: Requester) -> ConnectionId {
    engine
        .create_connection(
            requester,
            NewConnectionInput {
                connector_id: CONNECTOR.to_owned(),
                credential: SecretString::new(r#"{"password":"not-a-real-password"}"#.to_owned()),
                application: None,
            },
        )
        .await
        .expect("create")
}

/// Runs one due sync now and returns its final status.
async fn sync_now(
    store: &dyn Store,
    engine: &SyncEngine,
    connection: ConnectionId,
) -> SyncJobStatus {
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
    engine.poll_once(now).await.expect("poll").expect("ran")
}

/// An application shares the credentials that sign every request, so a
/// connector without a signing key cannot have one. Nothing is stored.
#[tokio::test]
async fn an_application_needs_a_signing_connector() {
    let (store, engine, _, alice) = setup().await;
    let input = NewApplicationInput {
        connector_id: CONNECTOR.to_owned(),
        name: "Family application".to_owned(),
        credential: SecretString::new(r#"{"password":"not-a-real-password"}"#.to_owned()),
    };
    assert_eq!(
        engine.create_application(alice, input).await,
        Err(FacadeError::Invalid)
    );
    assert!(
        store
            .list_bank_applications(alice.household, alice.user)
            .await
            .expect("list")
            .is_empty()
    );
}

#[tokio::test]
async fn creating_a_connection_seals_and_schedules_it() {
    let (store, engine, _, alice) = setup().await;
    assert_eq!(engine.connectors().len(), 1);
    assert_eq!(engine.connectors()[0].id, CONNECTOR);

    // A malformed credential or an unknown connector stores nothing.
    for input in [
        NewConnectionInput {
            connector_id: CONNECTOR.to_owned(),
            credential: SecretString::new(r#"{"login":"x"}"#.to_owned()),
            application: None,
        },
        NewConnectionInput {
            connector_id: "no-such-bank".to_owned(),
            credential: SecretString::new(r#"{"password":"x"}"#.to_owned()),
            application: None,
        },
    ] {
        assert_eq!(
            engine.create_connection(alice, input).await,
            Err(FacadeError::Invalid)
        );
    }
    assert!(
        store
            .list_connections(alice.household)
            .await
            .expect("list")
            .is_empty()
    );

    let connection = create(&engine, alice).await;
    let secrets = store
        .connection_secrets(connection)
        .await
        .expect("read")
        .expect("exists");
    assert!(!secrets.sealed_credentials.is_empty());
    assert!(
        !secrets.sealed_credentials.contains("not-a-real-password"),
        "the credential is sealed"
    );
    let schedule = store
        .get_sync_schedule(connection)
        .await
        .expect("read")
        .expect("a default schedule");
    assert!(schedule.enabled);
    assert_eq!(
        schedule.interval_seconds,
        solde_services::DEFAULT_SYNC_INTERVAL_SECONDS
    );

    // Another household member is told nothing.
    let stranger = Requester {
        user: solde_core_domain::UserId::from_u128(0xbad),
        ..alice
    };
    assert_eq!(
        engine.source_status(stranger, connection).await,
        Err(FacadeError::NotFound)
    );
    assert_eq!(
        engine
            .choose_source(stranger, connection, SourceKind::EnableBanking)
            .await,
        Err(SourceChoiceError::Facade(FacadeError::NotFound))
    );
}

/// Opens a connection's sealed credential with the same key and AAD as the
/// engine, so the test checks the plaintext the connector will receive.
fn open_credentials(
    vault: &Vault,
    connection: ConnectionId,
    sealed: &str,
) -> BTreeMap<String, String> {
    let envelope: Sealed = serde_json::from_str(sealed).expect("sealed envelope");
    let bytes = vault
        .unseal(
            &envelope,
            connection.to_string().as_bytes(),
            b"credentials",
            1,
        )
        .expect("opens the sealed credentials");
    serde_json::from_slice(&bytes[..]).expect("credential JSON")
}

/// Replacing a credential follows the creation pipeline: a blank optional
/// field is dropped before sealing, and a refused blob changes nothing.
#[tokio::test]
async fn replacing_a_credential_drops_blank_optional_fields() {
    let (store, engine, _, alice) = setup().await;
    let connection = create(&engine, alice).await;
    let vault = Vault::new(&MasterKey::from_base64(&fake_key()).expect("valid key"), 1);

    engine
        .submit_credential(
            alice,
            CredentialInput {
                connection,
                credential: SecretString::new(
                    r#"{"password":"new-not-real","account":"   "}"#.to_owned(),
                ),
            },
        )
        .await
        .expect("a blank optional field is accepted");
    let sealed = store
        .connection_secrets(connection)
        .await
        .expect("read")
        .expect("exists");
    let fields = open_credentials(&vault, connection, &sealed.sealed_credentials);
    assert_eq!(fields.len(), 1, "the blank optional field is not sealed");
    assert_eq!(fields["password"], "new-not-real");

    assert_eq!(
        engine
            .submit_credential(
                alice,
                CredentialInput {
                    connection,
                    credential: SecretString::new(r#"{"password":"other","extra":"x"}"#.to_owned()),
                },
            )
            .await,
        Err(FacadeError::Invalid)
    );
    let after = store
        .connection_secrets(connection)
        .await
        .expect("read")
        .expect("exists");
    assert_eq!(
        after.sealed_credentials, sealed.sealed_credentials,
        "a refused credential changes nothing"
    );
}

#[tokio::test]
async fn a_broken_connector_proposes_and_only_the_owner_switches() {
    let (store, engine, bank, alice) = setup().await;
    let connection = create(&engine, alice).await;
    let mut events = engine.events().subscribe(alice);

    // Broken for three syncs: one proposal, the source never moves.
    bank.broken.store(true, Ordering::SeqCst);
    for _ in 0..3 {
        assert_eq!(
            sync_now(&*store, &engine, connection).await,
            SyncJobStatus::Failed
        );
    }
    let mut proposals = 0;
    while let Ok(Some(event)) =
        tokio::time::timeout(std::time::Duration::from_millis(20), events.recv()).await
    {
        if let SyncEvent::SourceProposal { offer, .. } = event {
            assert_eq!(offer, EnableBankingOffer::SetUp);
            proposals += 1;
        }
    }
    assert_eq!(proposals, 1, "one notification per breakage");
    let status = engine
        .source_status(alice, connection)
        .await
        .expect("status");
    assert_eq!(status.active, SourceKind::Direct);
    assert_eq!(status.proposal, Some(EnableBankingOffer::SetUp));

    // No Enable Banking connection: the switch is refused, nothing created.
    assert_eq!(
        engine
            .choose_source(alice, connection, SourceKind::EnableBanking)
            .await,
        Err(SourceChoiceError::EnableBankingRequired)
    );
    assert_eq!(
        engine
            .choose_source(alice, connection, SourceKind::Direct)
            .await,
        Err(SourceChoiceError::AlreadyActive)
    );

    // Once the owner has one, the proposal offers the switch.
    let enable_banking = store
        .create_connection(NewConnection {
            household_id: alice.household,
            owner_user_id: alice.user,
            connector_id: solde_sync::source::ENABLE_BANKING_CONNECTOR_ID.to_owned(),
            sealed_credentials: "sealed-fake".to_owned(),
            sealed_session: None,
        })
        .await
        .expect("enable banking connection");
    assert_eq!(
        engine
            .source_status(alice, connection)
            .await
            .expect("status")
            .proposal,
        Some(EnableBankingOffer::Switch)
    );
    assert_eq!(
        engine
            .choose_source(alice, enable_banking.id, SourceKind::Direct)
            .await,
        Err(SourceChoiceError::NotADirectConnection)
    );
    engine
        .choose_source(alice, connection, SourceKind::EnableBanking)
        .await
        .expect("switch");
    let status = engine
        .source_status(alice, connection)
        .await
        .expect("status");
    assert_eq!(status.active, SourceKind::EnableBanking);
    assert_eq!(status.proposal, None);

    // The direct connection now imports nothing: no trigger, no schedule run.
    assert_eq!(
        engine.trigger_background_sync(alice, connection).await,
        Err(FacadeError::Conflict)
    );
    let calls = bank.calls.load(Ordering::SeqCst);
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
    assert_eq!(engine.poll_once(now).await.expect("poll"), None);
    assert_eq!(bank.calls.load(Ordering::SeqCst), calls);

    // Back to direct on request; a working connector clears the breakage.
    engine
        .choose_source(alice, connection, SourceKind::Direct)
        .await
        .expect("switch back");
    bank.broken.store(false, Ordering::SeqCst);
    assert_eq!(
        sync_now(&*store, &engine, connection).await,
        SyncJobStatus::Succeeded
    );
    let status = engine
        .source_status(alice, connection)
        .await
        .expect("status");
    assert_eq!(status.proposal, None);
    assert_eq!(
        store
            .connection_source_state(connection)
            .await
            .expect("read")
            .expect("exists")
            .direct_broken_since,
        None
    );
}
