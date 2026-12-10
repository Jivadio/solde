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

use chrono::{TimeZone, Utc};
use solde_connector_sdk::{
    Aspsp, BankConnector, Capabilities, Clock, ConnectorError, ConnectorManifest, CredentialField,
    CredentialSet, JwtClaims, LoginContext, LoginOutcome, NaiveDate, RemoteAccount,
    RemoteAccountId, RemoteTransaction, RequestSigner, SessionBlob, Stability, Tz, async_trait,
    rs256_jwt,
};
use solde_core_domain::{ConnectionId, SyncJobStatus};
use solde_secrets::Vault;
use solde_services::{NewConnection, NewMemberInput, Store, SyncSchedule};
use solde_sync::{BuiltConnector, ConnectorSource, MasterKey, SyncConfig, SyncEngine};
use solde_sync_facade::{ConnectionDirectory, InteractiveSync, Requester, SecretString};

const KEY: &str = include_str!("../../connectors/connector-sdk/tests/data/signing-key.pk8.pem");
const CONNECTOR_ID: &str = "signing-test";
/// A connector whose signing key is optional: it works with or without one.
const OPTIONAL_ID: &str = "signing-optional";

fn manifest() -> ConnectorManifest {
    ConnectorManifest {
        id: CONNECTOR_ID,
        display_name: "Signing test bank",
        capabilities: Capabilities::none().with_accounts().with_transactions(),
        credential_fields: vec![
            CredentialField::text("application_id", "Application id"),
            CredentialField::secret("password", "Password"),
            CredentialField::signing_key("private_key", "Application private key"),
        ],
        setup_flow: "generic",
        stability: Stability::Experimental,
    }
}

fn optional_manifest() -> ConnectorManifest {
    ConnectorManifest {
        id: OPTIONAL_ID,
        display_name: "Optional signing bank",
        capabilities: Capabilities::none().with_accounts().with_transactions(),
        credential_fields: vec![
            CredentialField::text("application_id", "Application id"),
            CredentialField::secret("password", "Password"),
            CredentialField::signing_key("private_key", "Application private key").optional(),
        ],
        setup_flow: "generic",
        stability: Stability::Experimental,
    }
}

/// What a login saw: did it get a signer, and which credential fields?
#[derive(Default)]
struct Seen {
    signed: AtomicBool,
    credential_fields: Mutex<Vec<String>>,
}

/// A bank that signs when the engine gives it a signer, and refuses to run
/// without one when its manifest requires the key.
struct SigningBank {
    signer: Option<Arc<dyn RequestSigner>>,
    needs_signer: bool,
    seen: Arc<Seen>,
    /// What the bank announces as its expiry; the test can change it between
    /// two runs.
    expires: Arc<Mutex<Option<chrono::DateTime<Utc>>>>,
}

#[async_trait]
impl BankConnector for SigningBank {
    fn manifest(&self) -> ConnectorManifest {
        if self.needs_signer {
            manifest()
        } else {
            optional_manifest()
        }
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
        let Some(signer) = self.signer.as_ref() else {
            if self.needs_signer {
                return Err(ConnectorError::broken("no signer for this connection"));
            }
            return Ok(LoginOutcome::new(SessionBlob::new(b"session".to_vec())));
        };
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
        let outcome = LoginOutcome::new(SessionBlob::new(b"session".to_vec()));
        let expires = *self.expires.lock().expect("expiry");
        Ok(match expires {
            Some(expires) => outcome.with_valid_until(expires),
            None => outcome,
        })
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

    async fn aspsps(
        &self,
        credentials: &CredentialSet,
        country: Option<&str>,
    ) -> Result<Vec<Aspsp>, ConnectorError> {
        self.seen
            .signed
            .store(self.signer.is_some(), Ordering::SeqCst);
        if let Ok(mut fields) = self.seen.credential_fields.lock() {
            *fields = credentials.field_names().map(str::to_owned).collect();
        }
        Ok(vec![Aspsp {
            name: "Mock ASPSP".to_owned(),
            country: country.unwrap_or("FR").to_ascii_uppercase(),
        }])
    }
}

struct SigningConnectors {
    seen: Arc<Seen>,
    expires: Arc<Mutex<Option<chrono::DateTime<Utc>>>>,
}

impl ConnectorSource for SigningConnectors {
    fn build(
        &self,
        connector_id: &str,
        signer: Option<Arc<dyn RequestSigner>>,
    ) -> Result<BuiltConnector, ConnectorError> {
        let needs_signer = match connector_id {
            CONNECTOR_ID => true,
            OPTIONAL_ID => false,
            _ => return Err(ConnectorError::Unsupported),
        };
        Ok(BuiltConnector {
            connector: Box::new(SigningBank {
                signer,
                needs_signer,
                seen: Arc::clone(&self.seen),
                expires: Arc::clone(&self.expires),
            }),
            clock: Clock::system(Tz::UTC),
        })
    }

    fn manifest(&self, connector_id: &str) -> Option<ConnectorManifest> {
        match connector_id {
            CONNECTOR_ID => Some(manifest()),
            OPTIONAL_ID => Some(optional_manifest()),
            _ => None,
        }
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

/// A throwaway SQLite database file, removed on drop. A file (not `:memory:`)
/// because the tests drive the engine from a second task, and a pool may
/// recycle its single in-memory connection under load.
struct TempDb(std::path::PathBuf);

impl TempDb {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!("solde-signer-{}.db", uuid::Uuid::now_v7())))
    }

    fn url(&self) -> String {
        format!(
            "sqlite://{}",
            self.0.display().to_string().replace('\\', "/")
        )
    }
}

impl Drop for TempDb {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
        let _ = std::fs::remove_file(self.0.with_extension("db-wal"));
        let _ = std::fs::remove_file(self.0.with_extension("db-shm"));
    }
}

/// A household with one member and one signing connection, whose credentials
/// are `credentials` (a JSON object of strings), sealed the way the engine
/// seals them.
async fn setup(
    credentials: serde_json::Value,
) -> (Arc<dyn Store>, Requester, ConnectionId, TempDb) {
    setup_for(CONNECTOR_ID, credentials).await
}

async fn setup_for(
    connector_id: &str,
    credentials: serde_json::Value,
) -> (Arc<dyn Store>, Requester, ConnectionId, TempDb) {
    let db = TempDb::new();
    let store: Arc<dyn Store> = solde_services::connect(&db.url()).await.expect("store");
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
            connector_id: connector_id.to_owned(),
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
    (store, requester, connection.id, db)
}

fn engine(store: Arc<dyn Store>, seen: Arc<Seen>) -> Arc<SyncEngine> {
    engine_announcing(store, seen, Arc::new(Mutex::new(None)))
}

fn engine_announcing(
    store: Arc<dyn Store>,
    seen: Arc<Seen>,
    expires: Arc<Mutex<Option<chrono::DateTime<Utc>>>>,
) -> Arc<SyncEngine> {
    Arc::new(SyncEngine::new(
        store,
        &MasterKey::from_base64(&fake_key()).expect("valid key"),
        1,
        Arc::new(SigningConnectors { seen, expires }),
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
async fn the_bank_list_signs_with_the_key_and_keeps_it_from_the_connector() {
    let store: Arc<dyn Store> = solde_services::connect("sqlite::memory:")
        .await
        .expect("in-memory store");
    let seen = Arc::new(Seen::default());
    let engine = engine(Arc::clone(&store), Arc::clone(&seen));
    let credential = SecretString::new(
        serde_json::json!({
            "application_id": "app-1",
            "private_key": KEY,
        })
        .to_string(),
    );
    let banks = engine
        .aspsps(CONNECTOR_ID, credential, Some("fr".to_owned()))
        .await
        .expect("bank list");
    assert_eq!(banks.len(), 1);
    assert_eq!(banks[0].country, "FR");
    assert!(
        seen.signed.load(Ordering::SeqCst),
        "the lookup signed with the submitted key"
    );
    assert!(
        !seen
            .credential_fields
            .lock()
            .expect("fields")
            .iter()
            .any(|field| field == "private_key"),
        "the signing key never reaches the connector as text"
    );
}

#[tokio::test]
async fn an_unattended_sync_gets_the_signing_key() {
    let (store, _requester, connection, _db) = setup(serde_json::json!({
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
    let (store, requester, connection, _db) = setup(serde_json::json!({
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
async fn an_expired_announced_session_is_still_recorded() {
    let (store, _requester, connection, _db) = setup(serde_json::json!({
        "application_id": "app-1",
        "password": "not-a-real-password",
        "private_key": KEY,
    }))
    .await;
    let seen = Arc::new(Seen::default());
    // Long past: the run must stop, but the date is still what the renewal
    // notices and the "re-authorise" state need.
    let expired = Utc
        .timestamp_opt(1_600_000_000, 0)
        .single()
        .expect("valid instant");
    let engine = engine_announcing(
        Arc::clone(&store),
        Arc::clone(&seen),
        Arc::new(Mutex::new(Some(expired))),
    );
    schedule(&*store, connection).await;

    let status = engine
        .poll_once(Utc::now())
        .await
        .expect("poll")
        .expect("ran");
    assert_eq!(status, SyncJobStatus::NeedsUserAction);
    assert_eq!(
        store
            .connection_consent_expiry(connection)
            .await
            .expect("expiry"),
        Some(expired),
        "the announced date survives the refusal"
    );
}

#[tokio::test]
async fn a_revalidation_without_an_announcement_keeps_the_known_expiry() {
    let (store, _requester, connection, _db) = setup(serde_json::json!({
        "application_id": "app-1",
        "password": "not-a-real-password",
        "private_key": KEY,
    }))
    .await;
    let seen = Arc::new(Seen::default());
    // In the future, so the run proceeds and the session is saved.
    let announced = Utc
        .timestamp_opt(2_000_000_000, 0)
        .single()
        .expect("valid instant");
    let expiry = Arc::new(Mutex::new(Some(announced)));
    let engine = engine_announcing(Arc::clone(&store), Arc::clone(&seen), Arc::clone(&expiry));
    schedule(&*store, connection).await;
    assert_eq!(
        engine
            .poll_once(Utc::now())
            .await
            .expect("poll")
            .expect("ran"),
        SyncJobStatus::Succeeded
    );
    assert_eq!(
        store
            .connection_consent_expiry(connection)
            .await
            .expect("expiry"),
        Some(announced)
    );

    // The next revalidation announces nothing: the date we know stays.
    *expiry.lock().expect("expiry") = None;
    schedule(&*store, connection).await;
    assert_eq!(
        engine
            .poll_once(Utc::now())
            .await
            .expect("poll")
            .expect("ran"),
        SyncJobStatus::Succeeded
    );
    assert_eq!(
        store
            .connection_consent_expiry(connection)
            .await
            .expect("expiry"),
        Some(announced),
        "a connector that announces nothing must not erase a known expiry"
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
        let (store, _requester, connection, _db) = setup(credentials).await;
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

#[tokio::test]
async fn an_optional_signing_key_may_be_absent() {
    // Intake accepts a connection without the key; every sync then runs with
    // `signer: None` instead of failing on an opaque "signing key" error. A
    // key that is provided is still opened and used.
    for (credentials, signed) in [
        (
            serde_json::json!({
                "application_id": "app-1",
                "password": "not-a-real-password",
            }),
            false,
        ),
        (
            serde_json::json!({
                "application_id": "app-1",
                "password": "not-a-real-password",
                "private_key": KEY,
            }),
            true,
        ),
    ] {
        let (store, _requester, connection, _db) = setup_for(OPTIONAL_ID, credentials).await;
        let seen = Arc::new(Seen::default());
        let engine = engine(Arc::clone(&store), Arc::clone(&seen));
        schedule(&*store, connection).await;

        assert_eq!(
            engine
                .poll_once(Utc::now())
                .await
                .expect("poll")
                .expect("ran"),
            SyncJobStatus::Succeeded,
            "an absent optional signing key must not fail the job"
        );
        assert_eq!(seen.signed.load(Ordering::SeqCst), signed);
    }
}

#[tokio::test]
async fn a_failed_expiry_write_does_not_undo_the_saved_session() {
    let (store, _requester, connection, db) = setup(serde_json::json!({
        "application_id": "app-1",
        "password": "not-a-real-password",
        "private_key": KEY,
    }))
    .await;

    // Break only the expiry column, behind the store's back: recording the
    // date now fails, and the session must still be saved. `sqlx` is a
    // dev-dependency for exactly this: reaching the schema to force a real
    // database error, rather than mocking the whole `Store` trait.
    let pool = sqlx::SqlitePool::connect(&db.url()).await.expect("pool");
    sqlx::query("ALTER TABLE bank_connections DROP COLUMN consent_valid_until")
        .execute(&pool)
        .await
        .expect("drop the column");
    pool.close().await;

    let seen = Arc::new(Seen::default());
    let announced = Utc
        .timestamp_opt(2_000_000_000, 0)
        .single()
        .expect("valid instant");
    let engine = engine_announcing(
        Arc::clone(&store),
        Arc::clone(&seen),
        Arc::new(Mutex::new(Some(announced))),
    );
    schedule(&*store, connection).await;

    assert_eq!(
        engine
            .poll_once(Utc::now())
            .await
            .expect("poll")
            .expect("ran"),
        SyncJobStatus::Succeeded,
        "a best-effort write must never fail the job"
    );
    let secrets = store
        .connection_secrets(connection)
        .await
        .expect("secrets")
        .expect("exists");
    assert!(
        secrets.sealed_session.is_some(),
        "the session of a completed login was saved"
    );
    assert!(seen.signed.load(Ordering::SeqCst));
}
