// SPDX-License-Identifier: AGPL-3.0-or-later
//! Connections that reuse one bank application: merging the stored fields,
//! ownership and connector checks, and key rotation. The vault is opened here
//! with the same AAD the engine uses, so the sealed blobs are checked at the
//! plaintext level.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use chrono::{TimeZone as _, Utc};
use solde_connector_sdk::{
    Aspsp, BankConnector, Capabilities, Clock, ConnectorError, ConnectorManifest, CredentialField,
    CredentialSet, LoginContext, LoginOutcome, NaiveDate, RemoteAccount, RemoteAccountId,
    RemoteTransaction, RequestSigner, SessionBlob, Stability, async_trait,
};
use solde_core_domain::{BankApplicationId, ConnectionId, Role};
use solde_secrets::{MasterKey, Sealed, Vault};
use solde_services::{NewMemberInput, Store, Viewer};
use solde_sync::{BuiltConnector, ConnectorSource, SyncConfig, SyncEngine};
use solde_sync_facade::{
    ConnectionDirectory, FacadeError, NewApplicationInput, NewConnectionInput, Requester,
    SecretString,
};

const FAKE_HASH: &str = "$argon2id$v=19$m=19456,t=2,p=1$ZmFrZXNhbHQ$ZmFrZWhhc2hmb3J0ZXN0cw";
const CONNECTOR: &str = "test-application-bank";
const OTHER: &str = "test-other-bank";
/// The connector SDK's fake test key: no real credential.
const KEY: &str = include_str!("../../connectors/connector-sdk/tests/data/signing-key.pk8.pem");

fn manifest(id: &'static str) -> ConnectorManifest {
    ConnectorManifest {
        id,
        display_name: "Test application bank",
        capabilities: Capabilities::none().with_accounts(),
        credential_fields: vec![
            CredentialField::text("application_id", "Application ID"),
            CredentialField::text("aspsp_name", "Bank name"),
            CredentialField::text("aspsp_country", "Bank country"),
            CredentialField::signing_key("private_key", "Private key"),
            CredentialField::text("label", "Label").optional(),
        ],
        setup_flow: "generic",
        stability: Stability::Experimental,
    }
}

/// What the connector saw, for assertions: one bank lookup at a time.
#[derive(Default)]
struct Seen {
    fields: Mutex<Vec<String>>,
}

struct Instance(Arc<Seen>);

#[async_trait]
impl BankConnector for Instance {
    fn manifest(&self) -> ConnectorManifest {
        manifest(CONNECTOR)
    }

    async fn aspsps(
        &self,
        credentials: &CredentialSet,
        _country: Option<&str>,
    ) -> Result<Vec<Aspsp>, ConnectorError> {
        *self.0.fields.lock().expect("fields") =
            credentials.field_names().map(str::to_owned).collect();
        Ok(Vec::new())
    }

    async fn login(
        &self,
        _ctx: &LoginContext<'_>,
        _prev: Option<SessionBlob>,
    ) -> Result<LoginOutcome, ConnectorError> {
        Ok(LoginOutcome::new(SessionBlob::new(
            b"test-session".to_vec(),
        )))
    }

    async fn accounts(&self, _session: &SessionBlob) -> Result<Vec<RemoteAccount>, ConnectorError> {
        Ok(Vec::new())
    }

    async fn transactions(
        &self,
        _session: &SessionBlob,
        _account: &RemoteAccountId,
        _since: NaiveDate,
    ) -> Result<Vec<RemoteTransaction>, ConnectorError> {
        Ok(Vec::new())
    }
}

struct Source(Arc<Seen>);

impl ConnectorSource for Source {
    fn build(
        &self,
        connector_id: &str,
        _signer: Option<Arc<dyn RequestSigner>>,
    ) -> Result<BuiltConnector, ConnectorError> {
        if connector_id != CONNECTOR && connector_id != OTHER {
            return Err(ConnectorError::Unsupported);
        }
        Ok(BuiltConnector {
            connector: Box::new(Instance(Arc::clone(&self.0))),
            clock: Clock::fixed(NaiveDate::from_ymd_opt(2026, 1, 15).expect("valid date")),
        })
    }

    fn manifest(&self, connector_id: &str) -> Option<ConnectorManifest> {
        match connector_id {
            CONNECTOR => Some(manifest(CONNECTOR)),
            OTHER => Some(manifest(OTHER)),
            _ => None,
        }
    }

    fn manifests(&self) -> Vec<ConnectorManifest> {
        vec![manifest(CONNECTOR), manifest(OTHER)]
    }
}

struct Fixture {
    store: Arc<dyn Store>,
    engine: SyncEngine,
    vault: Vault,
    seen: Arc<Seen>,
    alice: Requester,
    bob: Requester,
    household: solde_core_domain::HouseholdId,
}

fn fake_key() -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode((0u8..32).collect::<Vec<u8>>())
}

async fn setup() -> Fixture {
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
    let alice_viewer = Viewer::load(&*store, alice.id).await.expect("viewer");
    let invitation =
        solde_services::create_invitation(&*store, &alice_viewer, Role::Member, Utc::now())
            .await
            .expect("invitation");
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
    .expect("bob joins");

    let key = MasterKey::from_base64(&fake_key()).expect("valid key");
    let seen: Arc<Seen> = Arc::new(Seen::default());
    let engine = SyncEngine::new(
        Arc::clone(&store),
        &key,
        1,
        Arc::new(Source(Arc::clone(&seen))),
        SyncConfig::with_worker("test-worker"),
    );
    let vault = Vault::new(&key, 1);
    Fixture {
        store,
        engine,
        vault,
        seen,
        alice: Requester {
            user: alice.id,
            household: household.id,
        },
        bob: Requester {
            user: bob.id,
            household: household.id,
        },
        household: household.id,
    }
}

fn credential(value: serde_json::Value) -> SecretString {
    SecretString::new(value.to_string())
}

async fn create_application(
    engine: &SyncEngine,
    requester: Requester,
    application_id: &str,
) -> BankApplicationId {
    engine
        .create_application(
            requester,
            NewApplicationInput {
                connector_id: CONNECTOR.to_owned(),
                name: "Family application".to_owned(),
                credential: credential(serde_json::json!({
                    "application_id": application_id,
                    "private_key": KEY,
                })),
            },
        )
        .await
        .expect("application")
}

fn open_credentials(
    vault: &Vault,
    connection: ConnectionId,
    sealed: &str,
) -> BTreeMap<String, String> {
    let sealed: Sealed = serde_json::from_str(sealed).expect("sealed envelope");
    let bytes = vault
        .unseal(
            &sealed,
            connection.to_string().as_bytes(),
            b"credentials",
            1,
        )
        .expect("opens the sealed credentials");
    serde_json::from_slice(&bytes[..]).expect("credential JSON")
}

fn connection_input(application: BankApplicationId, bank: &str) -> NewConnectionInput {
    NewConnectionInput {
        connector_id: CONNECTOR.to_owned(),
        credential: credential(serde_json::json!({
            "aspsp_name": bank,
            "aspsp_country": "FR",
        })),
        application: Some(application),
    }
}

/// The bank lookup hands the connector only real values: a blank optional
/// field is not sent as an empty string.
#[tokio::test]
async fn the_bank_lookup_never_hands_over_a_blank_optional_field() {
    let fixture = setup().await;
    let credential = SecretString::new(
        serde_json::json!({
            "application_id": "app-1",
            "private_key": KEY,
            "label": "   ",
        })
        .to_string(),
    );
    let banks = fixture
        .engine
        .aspsps(CONNECTOR, credential, None)
        .await
        .expect("lookup");
    assert!(banks.is_empty());
    let seen = fixture.seen.fields.lock().expect("fields").clone();
    assert!(seen.contains(&"application_id".to_owned()));
    assert!(
        !seen.contains(&"label".to_owned()),
        "a blank optional field is not handed to the connector"
    );
}

#[tokio::test]
async fn creating_a_connection_merges_the_application() {
    let fixture = setup().await;
    let application = create_application(&fixture.engine, fixture.alice, "app-1").await;
    let connection = fixture
        .engine
        .create_connection(
            fixture.alice,
            NewConnectionInput {
                connector_id: CONNECTOR.to_owned(),
                // A stale client copy: the stored application must win.
                credential: credential(serde_json::json!({
                    "application_id": "client-copy",
                    "private_key": "client-key",
                    "aspsp_name": "Fake Bank",
                    "aspsp_country": "FR",
                })),
                application: Some(application),
            },
        )
        .await
        .expect("connection");
    let secrets = fixture
        .store
        .connection_secrets(connection)
        .await
        .expect("secrets")
        .expect("exists");
    let fields = open_credentials(&fixture.vault, connection, &secrets.sealed_credentials);
    assert_eq!(fields["application_id"], "app-1");
    assert_eq!(
        fields["private_key"], KEY,
        "the stored key overrides the client"
    );
    assert_eq!(fields["aspsp_name"], "Fake Bank");
    assert_eq!(fields["aspsp_country"], "FR");
    assert_eq!(
        fixture
            .store
            .connection_application(connection)
            .await
            .expect("application"),
        Some(application)
    );
    assert!(
        fixture
            .store
            .get_sync_schedule(connection)
            .await
            .expect("schedule")
            .is_some(),
        "a connection with an application still gets its default schedule"
    );
}

#[tokio::test]
async fn refuses_another_members_or_another_connectors_application() {
    let fixture = setup().await;
    let application = create_application(&fixture.engine, fixture.alice, "app-1").await;

    let other_member = fixture
        .engine
        .create_connection(fixture.bob, connection_input(application, "Fake Bank"))
        .await;
    assert_eq!(other_member, Err(FacadeError::NotFound));

    let other_connector = fixture
        .engine
        .create_connection(
            fixture.alice,
            NewConnectionInput {
                connector_id: OTHER.to_owned(),
                ..connection_input(application, "Fake Bank")
            },
        )
        .await;
    assert_eq!(other_connector, Err(FacadeError::Invalid));

    assert!(
        fixture
            .store
            .list_connections(fixture.household)
            .await
            .expect("connections")
            .is_empty(),
        "a refused application stores nothing"
    );
}

#[tokio::test]
async fn rotating_the_key_reseals_every_linked_connection() {
    let fixture = setup().await;
    let application = create_application(&fixture.engine, fixture.alice, "app-1").await;
    let first = fixture
        .engine
        .create_connection(fixture.alice, connection_input(application, "Fake Bank A"))
        .await
        .expect("first connection");
    let second = fixture
        .engine
        .create_connection(fixture.alice, connection_input(application, "Fake Bank B"))
        .await
        .expect("second connection");

    let session = "sealed-session-1".to_owned();
    fixture
        .store
        .set_connection_session(first, Some(session.clone()))
        .await
        .expect("session");
    let expiry = Utc
        .timestamp_opt(1_800_000_000, 0)
        .single()
        .expect("valid instant");
    fixture
        .store
        .set_connection_consent_expiry(first, Some(expiry))
        .await
        .expect("consent");

    fixture
        .engine
        .replace_application_credential(
            fixture.alice,
            application,
            credential(serde_json::json!({
                "application_id": "app-2",
                "private_key": KEY,
            })),
        )
        .await
        .expect("rotation");

    for (connection, bank) in [(first, "Fake Bank A"), (second, "Fake Bank B")] {
        let secrets = fixture
            .store
            .connection_secrets(connection)
            .await
            .expect("secrets")
            .expect("exists");
        let fields = open_credentials(&fixture.vault, connection, &secrets.sealed_credentials);
        assert_eq!(fields["application_id"], "app-2");
        assert_eq!(fields["aspsp_name"], bank, "the bank is kept");
        assert_eq!(fields["private_key"], KEY);
        assert_eq!(
            fixture
                .store
                .connection_application(connection)
                .await
                .expect("application"),
            Some(application),
            "the connection keeps its application"
        );
    }

    let secrets = fixture
        .store
        .connection_secrets(first)
        .await
        .expect("secrets")
        .expect("exists");
    assert_eq!(secrets.sealed_session, Some(session), "the session is kept");
    assert_eq!(
        fixture
            .store
            .connection_consent_expiry(first)
            .await
            .expect("consent"),
        Some(expiry),
        "the consent expiry is kept"
    );
    assert!(
        fixture
            .store
            .active_sync_job(first)
            .await
            .expect("active job")
            .is_none(),
        "rotation queues no sync job"
    );
    assert!(
        fixture
            .store
            .latest_sync_job(first)
            .await
            .expect("latest job")
            .is_none(),
        "rotation records no sync job"
    );
}
