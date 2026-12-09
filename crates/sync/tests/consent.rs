// SPDX-License-Identifier: AGPL-3.0-or-later
//! Redirect-based consent, end to end through the engine: an interactive job
//! gets a callback target, the connector asks the owner to open the bank's
//! page, and the bank's redirect answers that challenge.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::Utc;
use solde_connector_sdk::{
    BankConnector, Capabilities, Challenge, ChallengeResponse, Clock, ConnectorError,
    ConnectorManifest, LoginContext, LoginOutcome, NaiveDate, RemoteAccount, RemoteAccountId,
    RemoteTransaction, SessionBlob, Stability, Tz, async_trait,
};
use solde_core_domain::{ConnectionId, SyncJobStatus};
use solde_secrets::Vault;
use solde_services::{NewConnection, NewMemberInput, Store};
use solde_sync::{
    BuiltConnector, ConnectorSource, ConsentCallback, MasterKey, SyncConfig, SyncEngine,
};
use solde_sync_facade::{FacadeError, InteractiveSync, Requester, SecretString};

const CONNECTOR_ID: &str = "redirect-test";
const PUBLIC_URL: &str = "https://solde.invalid";

#[derive(Default)]
struct Seen {
    state: Mutex<Option<String>>,
    code: Mutex<Option<String>>,
}

struct ConsentBank {
    seen: Arc<Seen>,
}

fn manifest() -> ConnectorManifest {
    ConnectorManifest {
        id: CONNECTOR_ID,
        display_name: "Redirect test bank",
        capabilities: Capabilities::none().with_accounts().with_transactions(),
        credential_fields: Vec::new(),
        setup_flow: "generic",
        stability: Stability::Experimental,
    }
}

#[async_trait]
impl BankConnector for ConsentBank {
    fn manifest(&self) -> ConnectorManifest {
        manifest()
    }

    async fn login(
        &self,
        ctx: &LoginContext<'_>,
        _prev: Option<SessionBlob>,
    ) -> Result<LoginOutcome, ConnectorError> {
        let target = ctx
            .redirect_target()
            .ok_or_else(|| ConnectorError::broken("no redirect target"))?;
        *self.seen.state.lock().expect("state") = Some(target.state.expose().to_owned());
        // What a bank does: send the owner to its consent page with our state.
        let consent = format!(
            "https://bank.invalid/consent?state={}",
            target.state.expose()
        );
        let answer = ctx
            .challenge(Challenge::Redirect {
                label: "Consent".to_owned(),
                url: consent,
            })
            .await?;
        let ChallengeResponse::Redirected { callback_url } = answer else {
            return Err(ConnectorError::broken("expected the callback URL"));
        };
        let params = ctx.verify_callback(&callback_url)?;
        // The bank may refuse instead of consenting.
        if params.expose("error") == Some("access_denied") {
            return Err(ConnectorError::ChallengeCancelled);
        }
        *self.seen.code.lock().expect("code") = Some(params.expose_required("code")?.to_owned());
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

struct ConsentConnectors {
    seen: Arc<Seen>,
}

impl ConnectorSource for ConsentConnectors {
    fn build(
        &self,
        connector_id: &str,
        _signer: Option<Arc<dyn solde_connector_sdk::RequestSigner>>,
    ) -> Result<BuiltConnector, ConnectorError> {
        if connector_id != CONNECTOR_ID {
            return Err(ConnectorError::Unsupported);
        }
        Ok(BuiltConnector {
            connector: Box::new(ConsentBank {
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

/// A throwaway SQLite database file, removed on drop. A file (not `:memory:`)
/// because each test drives the engine from a second task, and a pool may
/// recycle its single in-memory connection under load.
struct TempDb(std::path::PathBuf);

impl TempDb {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!("solde-consent-{}.db", uuid::Uuid::now_v7())))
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

async fn setup() -> (Arc<dyn Store>, Requester, ConnectionId, TempDb) {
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
            connector_id: CONNECTOR_ID.to_owned(),
            sealed_credentials: "placeholder".to_owned(),
            sealed_session: None,
        })
        .await
        .expect("connection");
    let key = MasterKey::from_base64(&fake_key()).expect("valid key");
    let sealed = Vault::new(&key, 1)
        .seal(
            connection.id.to_string().as_bytes(),
            b"credentials",
            1,
            b"{}",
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
    Arc::new(SyncEngine::new(
        store,
        &MasterKey::from_base64(&fake_key()).expect("valid key"),
        1,
        Arc::new(ConsentConnectors { seen }),
        SyncConfig {
            public_url: Some(PUBLIC_URL.to_owned()),
            ..SyncConfig::default()
        },
    ))
}

/// Runs the job and waits for its challenge to be registered.
async fn wait_for_challenge(
    engine: &Arc<SyncEngine>,
    connection: ConnectionId,
) -> solde_sync_facade::ChallengeKind {
    for _ in 0..200 {
        if let Some(waiting) = engine.challenges().waiting(connection) {
            return waiting.kind;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("no challenge was raised");
}

#[tokio::test]
async fn a_consent_callback_answers_the_waiting_challenge() {
    let (store, requester, connection, _db) = setup().await;
    let seen = Arc::new(Seen::default());
    let engine = engine(store, Arc::clone(&seen));
    engine
        .request_interactive_sync(requester, connection)
        .await
        .expect("interactive");
    let poller = tokio::spawn({
        let engine = Arc::clone(&engine);
        async move { engine.poll_once(Utc::now()).await }
    });

    assert_eq!(
        wait_for_challenge(&engine, connection).await,
        solde_sync_facade::ChallengeKind::Redirect
    );
    let state = seen.state.lock().expect("state").clone().expect("state");
    engine
        .complete_redirect(
            CONNECTOR_ID,
            SecretString::new(format!("code=auth-code-1&state={state}")),
        )
        .await
        .expect("callback");

    let status = poller.await.expect("task").expect("poll").expect("ran");
    assert_eq!(status, SyncJobStatus::Succeeded);
    assert_eq!(
        seen.code.lock().expect("code").as_deref(),
        Some("auth-code-1"),
        "the connector verified the callback and read the code"
    );

    // The state is single use.
    assert_eq!(
        engine
            .complete_redirect(
                CONNECTOR_ID,
                SecretString::new(format!("code=again&state={state}"))
            )
            .await,
        Err(FacadeError::NotFound)
    );
}

#[tokio::test]
async fn a_callback_for_another_connector_or_a_wrong_state_is_refused() {
    let (store, requester, connection, _db) = setup().await;
    let seen = Arc::new(Seen::default());
    let engine = engine(store, Arc::clone(&seen));
    engine
        .request_interactive_sync(requester, connection)
        .await
        .expect("interactive");
    let poller = tokio::spawn({
        let engine = Arc::clone(&engine);
        async move { engine.poll_once(Utc::now()).await }
    });
    wait_for_challenge(&engine, connection).await;
    let state = seen.state.lock().expect("state").clone().expect("state");

    for (connector, callback_state) in [("another-bank", state.as_str()), (CONNECTOR_ID, "nope")] {
        assert_eq!(
            engine
                .complete_redirect(
                    connector,
                    SecretString::new(format!("code=x&state={callback_state}"))
                )
                .await,
            Err(FacadeError::NotFound)
        );
    }
    // An empty query names no consent at all.
    assert_eq!(
        engine
            .complete_redirect(CONNECTOR_ID, SecretString::new(String::new()))
            .await,
        Err(FacadeError::NotFound)
    );

    // The real callback still works afterwards: the bad attempts changed
    // nothing.
    engine
        .complete_redirect(
            CONNECTOR_ID,
            SecretString::new(format!("code=auth-code-2&state={state}")),
        )
        .await
        .expect("callback");
    let status = poller.await.expect("task").expect("poll").expect("ran");
    assert_eq!(status, SyncJobStatus::Succeeded);
}

#[tokio::test]
async fn a_refused_consent_asks_for_the_owner_again() {
    let (store, requester, connection, _db) = setup().await;
    let seen = Arc::new(Seen::default());
    let engine = engine(store, Arc::clone(&seen));
    engine
        .request_interactive_sync(requester, connection)
        .await
        .expect("interactive");
    let poller = tokio::spawn({
        let engine = Arc::clone(&engine);
        async move { engine.poll_once(Utc::now()).await }
    });
    wait_for_challenge(&engine, connection).await;
    let state = seen.state.lock().expect("state").clone().expect("state");

    // The owner refused at the bank: the connector sees the error and the job
    // waits for them again instead of failing for good.
    engine
        .complete_redirect(
            CONNECTOR_ID,
            SecretString::new(format!("error=access_denied&state={state}")),
        )
        .await
        .expect("callback");
    let status = poller.await.expect("task").expect("poll").expect("ran");
    assert_eq!(status, SyncJobStatus::NeedsUserAction);
    assert!(
        seen.code.lock().expect("code").is_none(),
        "a refusal carries no code"
    );
}
