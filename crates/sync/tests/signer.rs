// SPDX-License-Identifier: AGPL-3.0-or-later
//! A connection whose manifest declares a signing key: the engine opens it
//! from the vault for every sync, unattended ones included, and hands the
//! connector a [`RequestSigner`] instead of a credential. An interactive
//! login still never sees the key as text.
//!
//! The key below is the throwaway one of the SDK signing tests: it signs
//! nothing real.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use chrono::Utc;
use solde_connector_sdk::{
    BankConnector, Capabilities, Clock, ConnectorError, ConnectorManifest, CredentialField,
    CredentialKind, JwtClaims, LoginContext, LoginOutcome, NaiveDate, RemoteAccount,
    RemoteAccountId, RemoteTransaction, RequestSigner, SessionBlob, Stability, Tz, async_trait,
    rs256_jwt,
};
use solde_core_domain::{ConnectionId, SyncJobStatus};
use solde_secrets::Vault;
use solde_services::{NewConnection, NewMemberInput, Store, SyncSchedule};
use solde_sync::{BuiltConnector, ConnectorSource, MasterKey, SyncConfig, SyncEngine};
use solde_sync_facade::{InteractiveSync, Requester};

const KEY: &str = include_str!("../../connectors/connector-sdk/tests/data/signing-key.pk8.pem");
const CONNECTOR_ID: &str = "signing-test";

fn manifest() -> ConnectorManifest {
    ConnectorManifest {
        id: CONNECTOR_ID,
        display_name: "Signing test bank",
        capabilities: Capabilities::none().with_accounts().with_transactions(),
        credential_fields: vec![
            CredentialField {
                name: "application_id",
                label: "Application id",
                kind: CredentialKind::Text,
            },
            CredentialField {
                name: "password",
                label: "Password",
                kind: CredentialKind::Secret,
            },
            CredentialField {
                name: "private_key",
                label: "Application private key",
                kind: CredentialKind::SigningKey,
            },
        ],
        stability: Stability::Experimental,
    }
}

/// What a login saw: did it get a signer, and which credential fields?
#[derive(Default)]
struct Seen {
    signed: AtomicBool,
    credential_fields: Mutex<Vec<String>>,
}

/// A bank that can only work if the engine gave it a signer.
struct SigningBank {
    signer: Option<Arc<dyn RequestSigner>>,
    seen: Arc<Seen>,
}

#[async_trait]
impl BankConnector for SigningBank {
    fn manifest(&self) -> ConnectorManifest {
        manifest()
    }

    async fn login(
        &self,
        ctx: &LoginContext<'_>,
        _prev: Option<SessionBlob>,
    ) -> Result<LoginOutcome, ConnectorError> {
        if let Some(credentials) = ctx.credentials()
            && let Ok(mut seen) = self.seen.credential_fields.lock()
        {
            *seen = credentials.field_names().map(str::to_owned).collect();
        }
        let signer = self
            .signer
            .as_ref()
            .ok_or_else(|| ConnectorError::broken("no signer for this connection"))?;
        let claims = JwtClaims {
            issuer: "issuer.example".to_owned(),
            audience: "api.example".to_owned(),
            issued_at: 1_760_000_000,
            expires_at: 1_760_003_600,
        };
        let token = rs256_jwt(signer.as_ref(), "app-1", &claims)
            .map_err(|_| ConnectorError::broken("cannot sign"))?;
        if token.expose().split('.').count() != 3 {
            return Err(ConnectorError::broken("a JWT has three parts"));
        }
        self.seen.signed.store(true, Ordering::SeqCst);
        Ok(LoginOutcome::new(SessionBlob::new(b"session".to_vec())))
    }

    async fn accounts(&self, _s: &SessionBlob) -> Result<Vec<RemoteAccount>, ConnectorError> {
        Ok(Vec::new())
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

struct SigningConnectors {
    seen: Arc<Seen>,
}

impl ConnectorSource for SigningConnectors {
    fn build(
        &self,
        connector_id: &str,
        signer: Option<Arc<dyn RequestSigner>>,
    ) -> Result<BuiltConnector, ConnectorError> {
        if connector_id != CONNECTOR_ID {
            return Err(ConnectorError::Unsupported);
        }
        Ok(BuiltConnector {
            connector: Box::new(SigningBank {
                signer,
                seen: Arc::clone(&self.seen),
            }),
            clock: Clock::system(Tz::UTC),
        })
    }

    fn manifest(&self, connector_id: &str) -> Option<ConnectorManifest> {
        (connector_id == CONNECTOR_ID).then(manifest)
    }
}

/// An obviously fake master key: bytes 0..32 in base64.
fn fake_key() -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode((0u8..32).collect::<Vec<u8>>())
}

fn vault() -> Vault {
    Vault::new(&MasterKey::from_base64(&fake_key()).expect("valid key"), 1)
}

/// A household with one member and one signing connection, whose credentials
/// are `credentials` (a JSON object of strings), sealed the way the engine
/// seals them.
async fn setup(credentials: serde_json::Value) -> (Arc<dyn Store>, Requester, ConnectionId) {
    let store: Arc<dyn Store> = solde_services::connect("sqlite::memory:")
        .await
        .expect("in-memory store");
    let (household, alice) = solde_services::bootstrap(
        &*store,
        "Fake home",
        NewMemberInput {
            name: "Alice Test".to_owned(),
            email: "alice@example.test".to_owned(),
            password_hash: "$argon2id$v=19$m=19456,t=2,p=1$ZmFrZXNhbHQ$ZmFrZWhhc2hmb3J0ZXN0cw"
                .to_owned(),
        },
    )
    .await
    .expect("bootstrap");
    let connection = store
        .create_connection(NewConnection {
            household_id: household.id,
            owner_user_id: alice.id,
            connector_id: CONNECTOR_ID.to_owned(),
            sealed_credentials: "placeholder".to_owned(),
            sealed_session: None,
        })
        .await
        .expect("connection");
    let sealed = vault()
        .seal(
            connection.id.to_string().as_bytes(),
            b"credentials",
            1,
            credentials.to_string().as_bytes(),
        )
        .expect("seal");
    store
        .set_connection_credentials(connection.id, serde_json::to_string(&sealed).expect("json"))
        .await
        .expect("credentials");
    let requester = Requester {
        user: alice.id,
        household: household.id,
    };
    (store, requester, connection.id)
}

fn engine(store: Arc<dyn Store>, seen: Arc<Seen>) -> Arc<SyncEngine> {
    Arc::new(SyncEngine::new(
        store,
        &MasterKey::from_base64(&fake_key()).expect("valid key"),
        1,
        Arc::new(SigningConnectors { seen }),
        SyncConfig::with_worker("test-worker"),
    ))
}

async fn schedule(store: &dyn Store, connection: ConnectionId) {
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
}

#[tokio::test]
async fn an_unattended_sync_gets_the_signing_key() {
    let (store, _requester, connection) = setup(serde_json::json!({
        "application_id": "app-1",
        "password": "not-a-real-password",
        "private_key": KEY,
    }))
    .await;
    let seen = Arc::new(Seen::default());
    let engine = engine(Arc::clone(&store), Arc::clone(&seen));
    schedule(&*store, connection).await;

    let status = engine
        .poll_once(Utc::now())
        .await
        .expect("poll")
        .expect("ran");
    assert_eq!(status, SyncJobStatus::Succeeded);
    assert!(
        seen.signed.load(Ordering::SeqCst),
        "the connector signed with the key the engine opened"
    );
    assert!(
        seen.credential_fields.lock().expect("fields").is_empty(),
        "an unattended login gets no credentials at all"
    );
    assert!(
        engine.challenges().waiting(connection).is_none(),
        "signing never surfaces a 2FA challenge"
    );
}

#[tokio::test]
async fn an_interactive_login_never_receives_the_signing_key() {
    let (store, requester, connection) = setup(serde_json::json!({
        "application_id": "app-1",
        "password": "not-a-real-password",
        "private_key": KEY,
    }))
    .await;
    let seen = Arc::new(Seen::default());
    let engine = engine(Arc::clone(&store), Arc::clone(&seen));
    engine
        .request_interactive_sync(requester, connection)
        .await
        .expect("interactive");
    let status = engine
        .poll_once(Utc::now())
        .await
        .expect("poll")
        .expect("ran");
    assert_eq!(status, SyncJobStatus::Succeeded);
    assert!(seen.signed.load(Ordering::SeqCst));
    let fields = seen.credential_fields.lock().expect("fields").clone();
    assert!(fields.contains(&"password".to_owned()), "{fields:?}");
    assert!(fields.contains(&"application_id".to_owned()), "{fields:?}");
    assert!(
        !fields.contains(&"private_key".to_owned()),
        "the key never travels as text: {fields:?}"
    );
}

#[tokio::test]
async fn a_signing_key_that_cannot_be_opened_fails_the_job() {
    // A key that is not a PKCS#8 PEM, then no key at all.
    for credentials in [
        serde_json::json!({
            "application_id": "app-1",
            "password": "not-a-real-password",
            "private_key": "not a PKCS#8 key",
        }),
        serde_json::json!({
            "application_id": "app-1",
            "password": "not-a-real-password",
        }),
    ] {
        let (store, _requester, connection) = setup(credentials).await;
        let seen = Arc::new(Seen::default());
        let engine = engine(Arc::clone(&store), Arc::clone(&seen));
        schedule(&*store, connection).await;

        let status = engine
            .poll_once(Utc::now())
            .await
            .expect("poll")
            .expect("ran");
        assert_eq!(status, SyncJobStatus::Failed);
        assert!(
            !seen.signed.load(Ordering::SeqCst),
            "the connector never ran, so nothing was signed"
        );
        assert!(
            engine.challenges().waiting(connection).is_none(),
            "a broken key asks for no 2FA either"
        );
    }
}
