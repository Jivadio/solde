// SPDX-License-Identifier: AGPL-3.0-or-later
//! Handler-level tests of the REST API (AC2 among them), on every backend.
//!
//! - SQLite in memory always runs.
//! - PostgreSQL runs when `SOLDE_TEST_DATABASE_URL` points at a database the
//!   tests may create schemas in; each test gets its own schema, dropped at
//!   the end. Without the variable the PostgreSQL tests pass after printing
//!   why they skipped, except under CI (`CI` set), where they fail.
//!
//! Every response body is recorded and checked, at the end of each test,
//! for passwords, password hashes and session or token hashes. All names,
//! emails and passwords below are fake.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::str::FromStr as _;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock};

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use http_body_util::BodyExt as _;
use serde_json::{Value, json};
use solde_api::{ApiConfig, BoxFuture, SetupCode, SyncBackend, TrustedProxies};
use solde_core_domain::{
    AccountId, BankApplicationId, ConnectionId, Currency, Date, HouseholdId, Money,
    TransactionStatus, UserId,
};
use solde_services::{
    BankApplication, IncomingTransaction, NewBankApplication, NewConnection, Store,
    default_schedule,
};
use solde_sync_facade::{
    AspspInfo, ChallengeView, ConnectorInfo, ConnectorStability, ConsentCallback,
    CredentialFieldInfo, CredentialFieldKind, EventStream, FacadeError, NewApplicationInput,
    NewConnectionInput, Requester, SourceChoiceError, SourceKind, SourceStatus, SyncEvent,
    SyncJobView,
};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use tower::ServiceExt as _;

const PG_URL_VAR: &str = "SOLDE_TEST_DATABASE_URL";

/// A fake password, different on every call.
fn fake_password() -> String {
    uuid::Uuid::now_v7().to_string()
}
/// Fake passwords, random per run: no literal credentials in the code.
static ALICE_PASSWORD: LazyLock<String> = LazyLock::new(fake_password);
static BOB_PASSWORD: LazyLock<String> = LazyLock::new(fake_password);
/// Fake IBAN (repository convention: `FR76`, zeros, valid checksum).
const FAKE_IBAN: &str = "FR76 0000 0000 0000 0000 0000 000";

// --- Harness -----------------------------------------------------------

#[derive(Clone, Copy)]
enum Db {
    Sqlite,
    Postgres,
}

/// Builds the sync backend once the store exists.
type SyncFactory = Box<dyn FnOnce(Arc<dyn Store>) -> Arc<dyn SyncBackend> + 'static>;

/// One API on a fresh database, recording every response body.
struct TestApi {
    router: Router,
    /// The store behind the router, to seed data without the API.
    store: Arc<dyn Store>,
    /// The one-time setup code the router was given.
    setup_code: String,
    pg: Option<(PgConnectOptions, String)>,
    bodies: std::sync::Mutex<Vec<String>>,
    /// Values that must never appear in a body (passwords, session tokens,
    /// hashes).
    secrets: std::sync::Mutex<Vec<String>>,
}

/// One request to send.
struct Req<'a> {
    method: Method,
    path: &'a str,
    body: Option<Value>,
    cookie: Option<&'a str>,
    bearer: Option<&'a str>,
    /// Sends the body as JSON but without a `Content-Type`.
    no_content_type: bool,
    peer: SocketAddr,
    forwarded_for: Option<&'a str>,
    /// A session token injected as an in-process extension, the way a desktop
    /// host would, instead of a cookie.
    desktop_token: Option<&'a str>,
}

impl<'a> Req<'a> {
    fn new(method: Method, path: &'a str) -> Self {
        Req {
            method,
            path,
            body: None,
            cookie: None,
            bearer: None,
            no_content_type: false,
            peer: "192.0.2.10:40000".parse().expect("addr"),
            forwarded_for: None,
            desktop_token: None,
        }
    }
    fn get(path: &'a str) -> Self {
        Self::new(Method::GET, path)
    }
    fn post(path: &'a str, body: Value) -> Self {
        Self::new(Method::POST, path).json(body)
    }
    fn json(mut self, body: Value) -> Self {
        self.body = Some(body);
        self
    }
    fn cookie(mut self, cookie: &'a str) -> Self {
        self.cookie = Some(cookie);
        self
    }
    fn bearer(mut self, token: &'a str) -> Self {
        self.bearer = Some(token);
        self
    }
    /// Sends the session token the way a desktop host does: an in-process
    /// request extension, never a header.
    fn desktop_session(mut self, token: &'a str) -> Self {
        self.desktop_token = Some(token);
        self
    }
    fn peer(mut self, peer: &str) -> Self {
        self.peer = peer.parse().expect("addr");
        self
    }
    fn forwarded_for(mut self, value: &'a str) -> Self {
        self.forwarded_for = Some(value);
        self
    }
}

struct Res {
    status: StatusCode,
    headers: HeaderMap,
    body: Value,
}

impl Res {
    fn code(&self) -> &str {
        self.body["code"].as_str().unwrap_or("")
    }
    /// The session cookie pair (`solde_session=...`) set by this response.
    fn session(&self) -> String {
        let set = self.set_cookie();
        set.split(';').next().expect("cookie pair").to_owned()
    }
    fn set_cookie(&self) -> String {
        self.headers
            .get(header::SET_COOKIE)
            .expect("set-cookie")
            .to_str()
            .expect("ascii")
            .to_owned()
    }
}

impl TestApi {
    async fn open(db: Db, config: ApiConfig) -> Option<Self> {
        Self::open_inner(db, config, None).await
    }

    async fn open_with_sync(
        db: Db,
        config: ApiConfig,
        make_sync: impl FnOnce(Arc<dyn Store>) -> Arc<dyn SyncBackend> + 'static,
    ) -> Option<Self> {
        Self::open_inner(db, config, Some(Box::new(make_sync))).await
    }

    async fn open_inner(db: Db, config: ApiConfig, sync: Option<SyncFactory>) -> Option<Self> {
        let (store, pg) = match db {
            Db::Sqlite => (
                solde_services::connect("sqlite::memory:")
                    .await
                    .expect("open memory"),
                None,
            ),
            Db::Postgres => {
                let Ok(url) = std::env::var(PG_URL_VAR) else {
                    assert!(
                        std::env::var_os("CI").is_none(),
                        "{PG_URL_VAR} must be set in CI: PostgreSQL tests may not skip there"
                    );
                    eprintln!("skipping PostgreSQL API test: {PG_URL_VAR} is not set");
                    return None;
                };
                let base = PgConnectOptions::from_str(&url).expect("valid SOLDE_TEST_DATABASE_URL");
                let schema = format!("solde_api_{}", uuid::Uuid::now_v7().simple());
                run_pg(&base, &format!("CREATE SCHEMA {schema}")).await;
                let separator = if url.contains('?') { '&' } else { '?' };
                let store_url = format!("{url}{separator}options=-c%20search_path%3D{schema}");
                let store = solde_services::connect(&store_url)
                    .await
                    .expect("connect postgres");
                (store, Some((base, schema)))
            }
        };
        let mut config = config;
        let code = config
            .setup_code
            .get_or_insert_with(|| SetupCode::generate().expect("random"));
        let setup_code = code.expose().to_owned();
        let router = match sync {
            Some(make_sync) => {
                let sync = make_sync(Arc::clone(&store));
                solde_api::router_with_sync(Arc::clone(&store), config, sync).expect("router")
            }
            None => solde_api::router(Arc::clone(&store), config).expect("router"),
        };
        Some(TestApi {
            router,
            store,
            setup_code,
            pg,
            bodies: Default::default(),
            secrets: Default::default(),
        })
    }

    async fn send(&self, req: Req<'_>) -> Res {
        let mut builder = Request::builder().method(req.method).uri(req.path);
        if let Some(cookie) = req.cookie {
            builder = builder.header(header::COOKIE, cookie);
        }
        if let Some(token) = req.bearer {
            builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        if let Some(value) = req.forwarded_for {
            builder = builder.header("x-forwarded-for", value);
        }
        let body = match req.body {
            Some(value) => {
                if !req.no_content_type {
                    builder = builder.header(header::CONTENT_TYPE, "application/json");
                }
                Body::from(value.to_string())
            }
            None => Body::empty(),
        };
        let mut request = builder.body(body).expect("request");
        request.extensions_mut().insert(ConnectInfo(req.peer));
        if let Some(token) = req.desktop_token {
            request
                .extensions_mut()
                .insert(solde_api::DesktopSession::new(token.to_owned()));
        }
        let response = self
            .router
            .clone()
            .oneshot(request)
            .await
            .expect("response");
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes();
        let text = String::from_utf8(bytes.to_vec()).expect("utf-8 body");
        assert_eq!(
            headers.get(header::CACHE_CONTROL).map(|v| v.as_bytes()),
            Some(&b"no-store"[..]),
            "API answers are never cached"
        );
        assert_eq!(
            headers
                .get(header::X_CONTENT_TYPE_OPTIONS)
                .map(|v| v.as_bytes()),
            Some(&b"nosniff"[..]),
            "API answers are never sniffed"
        );
        if let Some(set) = headers.get(header::SET_COOKIE) {
            let pair = set.to_str().expect("ascii");
            if let Some(token) = pair
                .split(';')
                .next()
                .and_then(|p| p.split_once('='))
                .map(|(_, v)| v.to_owned())
                .filter(|v| !v.is_empty())
            {
                self.secret(&solde_services::hash_token(&token));
                self.secret(&token);
            }
        }
        let body = if text.is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&text).expect("JSON body")
        };
        self.bodies.lock().expect("lock").push(text);
        Res {
            status,
            headers,
            body,
        }
    }

    fn secret(&self, value: &str) {
        self.secrets.lock().expect("lock").push(value.to_owned());
    }

    /// Checks the recorded bodies, then drops the PostgreSQL schema.
    async fn finish(self) {
        let bodies = self.bodies.lock().expect("lock").clone();
        let mut secrets = self.secrets.lock().expect("lock").clone();
        secrets.extend([
            self.setup_code.clone(),
            ALICE_PASSWORD.to_owned(),
            BOB_PASSWORD.to_owned(),
            "$argon2".to_owned(),
            "password_hash".to_owned(),
            "token_hash".to_owned(),
        ]);
        for body in &bodies {
            for secret in &secrets {
                assert!(
                    !body.contains(secret.as_str()),
                    "a response body leaked a secret"
                );
            }
        }
        drop(self.router);
        drop(self.store);
        if let Some((base, schema)) = self.pg {
            run_pg(&base, &format!("DROP SCHEMA {schema} CASCADE")).await;
        }
    }

    /// Empties the PostgreSQL schema for the next household.
    async fn truncate(&self) {
        let (base, schema) = self.pg.as_ref().expect("PostgreSQL only");
        let options = base.clone().options([("search_path", schema.as_str())]);
        run_pg(&options, "TRUNCATE households CASCADE").await;
    }

    // --- Scenario helpers -------------------------------------------

    /// Bootstraps with Alice (admin); returns her session cookie.
    async fn setup_alice(&self) -> String {
        let res = self
            .send(Req::post(
                "/api/v1/setup",
                json!({
                    "setup_code": self.setup_code,
                    "household_name": "Test home",
                    "name": "Alice Test",
                    "email": "alice@example.test",
                    "password": ALICE_PASSWORD.as_str(),
                }),
            ))
            .await;
        assert_eq!(res.status, StatusCode::CREATED, "{:?}", res.body);
        assert_eq!(res.body["user"]["role"], "admin");
        res.session()
    }

    /// Alice invites Bob (member), who joins; returns Bob's cookie and id.
    async fn join_bob(&self, alice: &str) -> (String, String) {
        let invite = self
            .send(Req::post("/api/v1/invitations", json!({"role": "member"})).cookie(alice))
            .await;
        assert_eq!(invite.status, StatusCode::CREATED, "{:?}", invite.body);
        let token = invite.body["token"].as_str().expect("token").to_owned();
        self.secret(&solde_services::hash_token(&token));
        let joined = self
            .send(Req::post(
                "/api/v1/invitations/accept",
                json!({
                    "token": token,
                    "name": "Bob Test",
                    "email": "bob@example.test",
                    "password": BOB_PASSWORD.as_str(),
                }),
            ))
            .await;
        assert_eq!(joined.status, StatusCode::CREATED, "{:?}", joined.body);
        let id = joined.body["user"]["id"].as_str().expect("id").to_owned();
        (joined.session(), id)
    }

    async fn create_account(&self, cookie: &str, name: &str) -> String {
        let res = self
            .send(
                Req::post(
                    "/api/v1/accounts",
                    json!({"kind": "checking", "name": name, "currency": "EUR"}),
                )
                .cookie(cookie),
            )
            .await;
        assert_eq!(res.status, StatusCode::CREATED, "{:?}", res.body);
        assert_eq!(res.body["permission"], "owner");
        res.body["id"].as_str().expect("id").to_owned()
    }

    async fn login(&self, email: &str, password: &str, peer: &str) -> Res {
        self.send(
            Req::post(
                "/api/v1/auth/login",
                json!({"email": email, "password": password}),
            )
            .peer(peer),
        )
        .await
    }

    /// Mints an API token for the signed-in member and returns its secret.
    async fn bearer_token(&self, cookie: &str) -> String {
        let created = self
            .send(Req::post("/api/v1/tokens", json!({"name": "Test token"})).cookie(cookie))
            .await;
        assert_eq!(created.status, StatusCode::CREATED, "{:?}", created.body);
        let secret = created.body["secret"]
            .as_str()
            .expect("token secret")
            .to_owned();
        self.secret(&solde_services::hash_token(&secret));
        secret
    }
}

/// The smallest sync backend that lets the application routes run: it creates
/// rows, checks ownership, and answers the source/challenge reads the
/// connection view needs. The engine's own behaviour is tested in `solde-sync`.
struct ApplicationsBackend {
    store: Arc<dyn Store>,
}

impl ApplicationsBackend {
    async fn owned_application(
        &self,
        requester: Requester,
        id: BankApplicationId,
    ) -> Result<BankApplication, FacadeError> {
        self.store
            .get_bank_application(id)
            .await
            .map_err(|_| FacadeError::NotFound)?
            .filter(|application| {
                application.household_id == requester.household
                    && application.owner_user_id == requester.user
            })
            .ok_or(FacadeError::NotFound)
    }
}

fn field(name: &str, label: &str, kind: CredentialFieldKind) -> CredentialFieldInfo {
    CredentialFieldInfo {
        name: name.to_owned(),
        label: label.to_owned(),
        kind,
        required: true,
        constraints: solde_sync_facade::FieldConstraintsInfo::default(),
    }
}

impl SyncBackend for ApplicationsBackend {
    fn request_interactive_sync(
        &self,
        _requester: Requester,
        _connection: ConnectionId,
    ) -> BoxFuture<'_, Result<SyncJobView, FacadeError>> {
        Box::pin(async { Err(FacadeError::Unavailable) })
    }

    fn trigger_background_sync(
        &self,
        _requester: Requester,
        _connection: ConnectionId,
    ) -> BoxFuture<'_, Result<SyncJobView, FacadeError>> {
        Box::pin(async { Err(FacadeError::Unavailable) })
    }

    fn submit_credential(
        &self,
        _requester: Requester,
        _input: solde_sync_facade::CredentialInput,
    ) -> BoxFuture<'_, Result<(), FacadeError>> {
        Box::pin(async { Err(FacadeError::Unavailable) })
    }

    fn get_challenge(
        &self,
        _requester: Requester,
        _connection: ConnectionId,
    ) -> BoxFuture<'_, Result<Option<ChallengeView>, FacadeError>> {
        Box::pin(async { Ok(None) })
    }

    fn answer_challenge(
        &self,
        _requester: Requester,
        _challenge_id: String,
        _answer: solde_sync_facade::SecretString,
    ) -> BoxFuture<'_, Result<(), FacadeError>> {
        Box::pin(async { Err(FacadeError::Unavailable) })
    }

    fn connectors(&self) -> Vec<ConnectorInfo> {
        vec![ConnectorInfo {
            id: "enable-banking".to_owned(),
            display_name: "Enable Banking".to_owned(),
            setup_flow: "enable-banking".to_owned(),
            stability: ConnectorStability::Experimental,
            credential_fields: vec![
                field(
                    "application_id",
                    "Application ID",
                    CredentialFieldKind::Text,
                ),
                field("aspsp_name", "Bank name", CredentialFieldKind::Text),
                field("aspsp_country", "Bank country", CredentialFieldKind::Text),
                field(
                    "private_key",
                    "Private key",
                    CredentialFieldKind::SigningKey,
                ),
            ],
        }]
    }

    fn aspsps(
        &self,
        _connector_id: &str,
        _credential: solde_sync_facade::SecretString,
        _country: Option<String>,
    ) -> BoxFuture<'_, Result<Vec<AspspInfo>, FacadeError>> {
        Box::pin(async { Err(FacadeError::Unavailable) })
    }

    fn aspsps_for_application(
        &self,
        requester: Requester,
        application: BankApplicationId,
        _country: Option<String>,
    ) -> BoxFuture<'_, Result<Vec<AspspInfo>, FacadeError>> {
        Box::pin(async move {
            self.owned_application(requester, application).await?;
            Ok(vec![AspspInfo {
                name: "Fake Bank".to_owned(),
                country: "FR".to_owned(),
            }])
        })
    }

    fn create_application(
        &self,
        requester: Requester,
        input: NewApplicationInput,
    ) -> BoxFuture<'_, Result<BankApplicationId, FacadeError>> {
        Box::pin(async move {
            let application = self
                .store
                .create_bank_application(NewBankApplication {
                    household_id: requester.household,
                    owner_user_id: requester.user,
                    connector_id: input.connector_id,
                    name: input.name,
                    sealed_credentials: "sealed-application".to_owned(),
                })
                .await
                .map_err(|_| FacadeError::Conflict)?;
            Ok(application.id)
        })
    }

    fn replace_application_credential(
        &self,
        requester: Requester,
        application: BankApplicationId,
        _credential: solde_sync_facade::SecretString,
    ) -> BoxFuture<'_, Result<(), FacadeError>> {
        Box::pin(async move {
            self.owned_application(requester, application).await?;
            Ok(())
        })
    }

    fn create_connection(
        &self,
        requester: Requester,
        input: NewConnectionInput,
    ) -> BoxFuture<'_, Result<ConnectionId, FacadeError>> {
        Box::pin(async move {
            let application = match input.application {
                Some(id) => Some(self.owned_application(requester, id).await?),
                None => None,
            };
            if let Some(application) = &application
                && application.connector_id != input.connector_id
            {
                return Err(FacadeError::Invalid);
            }
            let owner = self
                .store
                .get_user(requester.user)
                .await
                .map_err(|_| FacadeError::Conflict)?
                .filter(|user| user.household_id == requester.household)
                .ok_or(FacadeError::NotFound)?;
            let connection = self
                .store
                .create_connection(NewConnection {
                    household_id: requester.household,
                    owner_user_id: owner.id,
                    connector_id: input.connector_id,
                    sealed_credentials: "sealed-connection".to_owned(),
                    sealed_session: None,
                })
                .await
                .map_err(|_| FacadeError::Conflict)?;
            if let Some(application) = application {
                self.store
                    .set_connection_application(connection.id, Some(application.id))
                    .await
                    .map_err(|_| FacadeError::Conflict)?;
            }
            self.store
                .set_sync_schedule(default_schedule(connection.id, chrono::Utc::now()))
                .await
                .map_err(|_| FacadeError::Conflict)?;
            Ok(connection.id)
        })
    }

    fn source_status(
        &self,
        _requester: Requester,
        _connection: ConnectionId,
    ) -> BoxFuture<'_, Result<SourceStatus, FacadeError>> {
        Box::pin(async {
            Ok(SourceStatus {
                active: SourceKind::EnableBanking,
                proposal: None,
            })
        })
    }

    fn choose_source(
        &self,
        _requester: Requester,
        _connection: ConnectionId,
        _source: SourceKind,
    ) -> BoxFuture<'_, Result<(), SourceChoiceError>> {
        Box::pin(async { Err(SourceChoiceError::Facade(FacadeError::Unavailable)) })
    }

    fn subscribe(&self, _requester: Requester) -> Box<dyn EventStream> {
        Box::new(NoEvents)
    }
}

struct NoEvents;

impl EventStream for NoEvents {
    fn next(&mut self) -> Pin<Box<dyn Future<Output = Option<SyncEvent>> + Send + '_>> {
        Box::pin(async { None })
    }
}

async fn run_pg(options: &PgConnectOptions, sql: &str) {
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(options.clone())
        .await
        .expect("connect to the test database");
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql.to_owned()))
        .execute(&pool)
        .await
        .expect("run schema statement");
    pool.close().await;
}

fn transaction(label: &str, minor: i64) -> Value {
    json!({
        "booking_date": "2026-03-01",
        "amount_minor": minor,
        "currency": "EUR",
        "label": label,
    })
}

/// Runs each listed test on every backend, with the default config.
macro_rules! on_backends {
    ($($name:ident),* $(,)?) => {
        mod sqlite {
            $(#[tokio::test] async fn $name() {
                super::run(super::Db::Sqlite, Default::default(), super::$name).await;
            })*
        }
        mod postgres {
            $(#[tokio::test] async fn $name() {
                super::run(super::Db::Postgres, Default::default(), super::$name).await;
            })*
        }
    };
}

async fn run(db: Db, config: ApiConfig, test: impl AsyncFnOnce(&TestApi)) {
    if let Some(api) = TestApi::open(db, config).await {
        test(&api).await;
        api.finish().await;
    }
}

async fn run_with_sync(db: Db, config: ApiConfig, test: impl AsyncFnOnce(&TestApi)) {
    if let Some(api) =
        TestApi::open_with_sync(db, config, |store| Arc::new(ApplicationsBackend { store })).await
    {
        test(&api).await;
        api.finish().await;
    }
}

/// Runs each listed test on every backend, with the application stub backend.
macro_rules! on_backends_sync {
    ($($name:ident),* $(,)?) => {
        mod sqlite_sync {
            $(#[tokio::test] async fn $name() {
                super::run_with_sync(super::Db::Sqlite, Default::default(), super::$name).await;
            })*
        }
        mod postgres_sync {
            $(#[tokio::test] async fn $name() {
                super::run_with_sync(super::Db::Postgres, Default::default(), super::$name).await;
            })*
        }
    };
}

on_backends!(
    setup_runs_once,
    login_logout,
    session_cookie_flags,
    rate_limit_ignores_forwarded_for_without_trusted_proxy,
    csrf_requires_json_on_cookie_writes,
    ac2_visibility_and_permissions,
    bearer_tokens,
    desktop_session_without_cookie,
    invitation_flow,
    invitation_revoke,
    account_edit,
    last_owner_and_validation,
    iban_duplicates_never_leak,
    minor_digits_follow_iso_4217,
    categories_and_personal_privacy,
    budgets_follow_visibility,
    all_transactions_follow_visibility,
    rule_preview_never_shows_private_transactions,
    internal_transfers_hide_the_other_side,
    setup_is_rate_limited,
);

on_backends_sync!(bank_applications_handler_rules);

// --- Tests -------------------------------------------------------------

/// Budgets: personal, exact to the minor unit, on the caller's visible
/// accounts, and never another member's.
async fn budgets_follow_visibility(api: &TestApi) {
    let alice = api.setup_alice().await;
    let (bob, bob_id) = api.join_bob(&alice).await;
    let joint = api.create_account(&alice, "Joint account").await;
    let grant = api
        .send(
            Req::new(
                Method::PUT,
                &format!("/api/v1/accounts/{joint}/access/{bob_id}"),
            )
            .cookie(&alice)
            .json(json!({"permission": "read"})),
        )
        .await;
    assert_eq!(grant.status, StatusCode::NO_CONTENT, "{:?}", grant.body);

    let catalog = api
        .send(Req::get("/api/v1/categories").cookie(&alice))
        .await;
    assert_eq!(catalog.status, StatusCode::OK);
    let groceries = catalog
        .body
        .as_array()
        .expect("array")
        .iter()
        .find(|category| category["key"] == "groceries")
        .and_then(|category| category["id"].as_str())
        .expect("groceries")
        .to_owned();

    let booking = |date: &str, minor: i64, extra: Value| {
        let mut body = json!({
            "booking_date": date,
            "amount_minor": minor,
            "currency": "EUR",
            "label": "Fake entry",
            "category_id": groceries,
        });
        if let (Some(fields), Some(object)) = (extra.as_object(), body.as_object_mut()) {
            for (key, value) in fields {
                object.insert(key.clone(), value.clone());
            }
        }
        body
    };
    for body in [
        booking("2026-10-01", -1_000, json!({})),
        booking("2026-10-31", -2_500, json!({})),
        // Left out: pending, income, another month.
        booking("2026-10-05", -9_000, json!({"status": "pending"})),
        booking("2026-10-06", 5_000, json!({})),
        booking("2026-11-01", -3_000, json!({})),
    ] {
        let res = api
            .send(Req::post(&format!("/api/v1/accounts/{joint}/transactions"), body).cookie(&alice))
            .await;
        assert_eq!(res.status, StatusCode::CREATED, "{:?}", res.body);
    }

    let create = api
        .send(
            Req::post(
                "/api/v1/budgets",
                json!({
                    "category_id": groceries,
                    "limit_minor": 40_000,
                    "year": 2026,
                    "month": 10,
                }),
            )
            .cookie(&alice),
        )
        .await;
    assert_eq!(create.status, StatusCode::CREATED, "{:?}", create.body);
    assert_eq!(create.body["spent_minor"], 3_500);
    assert_eq!(create.body["remaining_minor"], 36_500);
    assert_eq!(create.body["limit_minor"], 40_000);
    assert_eq!(create.body["currency"], "EUR");
    assert_eq!(create.body["minor_digits"], 2);
    assert_eq!(create.body["year"], 2026);
    assert_eq!(create.body["month"], 10);
    assert_eq!(create.body["category"]["id"], groceries);
    let alice_budget = create.body["id"].as_str().expect("id").to_owned();

    let listed = api
        .send(Req::get("/api/v1/budgets?year=2026&month=10").cookie(&alice))
        .await;
    assert_eq!(listed.status, StatusCode::OK);
    assert_eq!(listed.body.as_array().expect("array").len(), 1);
    assert_eq!(listed.body[0]["spent_minor"], 3_500);

    let bob_list = api
        .send(Req::get("/api/v1/budgets?year=2026&month=10").cookie(&bob))
        .await;
    assert_eq!(bob_list.status, StatusCode::OK);
    assert!(
        bob_list.body.as_array().expect("array").is_empty(),
        "budgets are personal"
    );

    let bob_budget = api
        .send(
            Req::post(
                "/api/v1/budgets",
                json!({
                    "category_id": groceries,
                    "currency": "EUR",
                    "limit_minor": 40_000,
                    "year": 2026,
                    "month": 10,
                }),
            )
            .cookie(&bob),
        )
        .await;
    assert_eq!(
        bob_budget.status,
        StatusCode::CREATED,
        "{:?}",
        bob_budget.body
    );
    assert_eq!(
        bob_budget.body["spent_minor"], 3_500,
        "the shared account feeds Bob's own budget"
    );
    let bob_id_budget = bob_budget.body["id"].as_str().expect("id").to_owned();

    let stolen_update = api
        .send(
            Req::new(Method::PATCH, &format!("/api/v1/budgets/{alice_budget}"))
                .cookie(&bob)
                .json(json!({"limit_minor": 1, "year": 2026, "month": 10})),
        )
        .await;
    assert_eq!(stolen_update.status, StatusCode::NOT_FOUND);
    assert_eq!(stolen_update.code(), "not_found");
    let stolen_delete = api
        .send(
            Req::new(Method::DELETE, &format!("/api/v1/budgets/{alice_budget}"))
                .cookie(&bob)
                .json(json!({})),
        )
        .await;
    assert_eq!(stolen_delete.status, StatusCode::NOT_FOUND);

    let updated = api
        .send(
            Req::new(Method::PATCH, &format!("/api/v1/budgets/{alice_budget}"))
                .cookie(&alice)
                .json(json!({"limit_minor": 50_000, "year": 2026, "month": 10})),
        )
        .await;
    assert_eq!(updated.status, StatusCode::OK, "{:?}", updated.body);
    assert_eq!(updated.body["limit_minor"], 50_000);
    assert_eq!(updated.body["remaining_minor"], 46_500);

    let next_month = api
        .send(Req::get("/api/v1/budgets?year=2026&month=11").cookie(&alice))
        .await;
    assert_eq!(next_month.status, StatusCode::OK);
    assert_eq!(
        next_month.body.as_array().expect("array").len(),
        1,
        "a budget recurs every month"
    );
    assert_eq!(next_month.body[0]["spent_minor"], 3_000);

    let detail = api
        .send(
            Req::get(&format!(
                "/api/v1/budgets/{alice_budget}/transactions?year=2026&month=10"
            ))
            .cookie(&alice),
        )
        .await;
    assert_eq!(detail.status, StatusCode::OK, "{:?}", detail.body);
    assert_eq!(detail.body["budget"]["spent_minor"], 3_500);
    let rows = detail.body["transactions"]
        .as_array()
        .expect("transactions");
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["amount_minor"], -2_500);
    assert_eq!(rows[1]["amount_minor"], -1_000);
    assert_eq!(rows[0]["category"]["id"], groceries);
    let first_page = api
        .send(
            Req::get(&format!(
                "/api/v1/budgets/{alice_budget}/transactions?year=2026&month=10&limit=1"
            ))
            .cookie(&alice),
        )
        .await;
    assert_eq!(first_page.status, StatusCode::OK);
    assert_eq!(first_page.body["transactions"][0]["amount_minor"], -2_500);
    let cursor = first_page.body["next_cursor"]
        .as_str()
        .expect("a next cursor")
        .to_owned();
    let second_page = api
        .send(
            Req::get(&format!(
                "/api/v1/budgets/{alice_budget}/transactions?year=2026&month=10&limit=1&cursor={cursor}"
            ))
            .cookie(&alice),
        )
        .await;
    assert_eq!(second_page.status, StatusCode::OK);
    assert_eq!(second_page.body["transactions"][0]["amount_minor"], -1_000);
    assert_eq!(second_page.body["next_cursor"], Value::Null);
    let foreign_cursor = api
        .send(
            Req::get(&format!(
                "/api/v1/budgets/{alice_budget}/transactions?year=2026&month=11&limit=1&cursor={cursor}"
            ))
            .cookie(&alice),
        )
        .await;
    assert_eq!(foreign_cursor.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(foreign_cursor.code(), "invalid_cursor");
    let invalid_month = api
        .send(
            Req::get(&format!(
                "/api/v1/budgets/{alice_budget}/transactions?year=2026&month=13&cursor={cursor}"
            ))
            .cookie(&alice),
        )
        .await;
    assert_eq!(invalid_month.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(invalid_month.code(), "invalid_budget_period");
    assert_eq!(
        api.send(
            Req::get(&format!(
                "/api/v1/budgets/{bob_id_budget}/transactions?year=2026&month=10"
            ))
            .cookie(&alice),
        )
        .await
        .status,
        StatusCode::NOT_FOUND,
        "another member's budget never leaks"
    );

    let duplicate = api
        .send(
            Req::post(
                "/api/v1/budgets",
                json!({
                    "category_id": groceries,
                    "limit_minor": 1,
                    "year": 2026,
                    "month": 10,
                }),
            )
            .cookie(&alice),
        )
        .await;
    assert_eq!(duplicate.status, StatusCode::CONFLICT);
    assert_eq!(duplicate.code(), "conflict");

    let retyped = api
        .send(
            Req::new(Method::PATCH, &format!("/api/v1/categories/{groceries}"))
                .cookie(&alice)
                .json(json!({"kind": "income"})),
        )
        .await;
    assert_eq!(retyped.status, StatusCode::CONFLICT);
    assert_eq!(retyped.code(), "category_in_use");

    let bad_period = api
        .send(Req::get("/api/v1/budgets?year=2026&month=13").cookie(&alice))
        .await;
    assert_eq!(bad_period.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(bad_period.code(), "invalid_budget_period");

    let income = api
        .send(
            Req::post(
                "/api/v1/categories",
                json!({"name": "Fake salary", "kind": "income", "color": "pine",
                       "shared": true}),
            )
            .cookie(&alice),
        )
        .await;
    assert_eq!(income.status, StatusCode::CREATED, "{:?}", income.body);
    let income_id = income.body["id"].as_str().expect("id");
    let refused = api
        .send(
            Req::post(
                "/api/v1/budgets",
                json!({
                    "category_id": income_id,
                    "limit_minor": 1,
                    "year": 2026,
                    "month": 10,
                }),
            )
            .cookie(&alice),
        )
        .await;
    assert_eq!(refused.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(refused.code(), "not_an_expense_category");

    let deleted = api
        .send(
            Req::new(Method::DELETE, &format!("/api/v1/budgets/{bob_id_budget}"))
                .cookie(&bob)
                .json(json!({})),
        )
        .await;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT);
    let bob_list = api
        .send(Req::get("/api/v1/budgets?year=2026&month=10").cookie(&bob))
        .await;
    assert!(bob_list.body.as_array().expect("array").is_empty());
}

/// Issue #51: Bob sees the joint side of Alice's transfer as an internal
/// transfer with no counterpart; Alice sees the counterpart. Entries typed
/// on an account Bob reads never pair with the hidden account.
async fn internal_transfers_hide_the_other_side(api: &TestApi) {
    let alice = api.setup_alice().await;
    let (bob, bob_id) = api.join_bob(&alice).await;
    let private = api.create_account(&alice, "Alice private").await;
    let joint = api.create_account(&alice, "Joint account").await;
    let grant = api
        .send(
            Req::new(
                Method::PUT,
                &format!("/api/v1/accounts/{joint}/access/{bob_id}"),
            )
            .cookie(&alice)
            .json(json!({"permission": "read"})),
        )
        .await;
    assert_eq!(grant.status, StatusCode::NO_CONTENT, "{:?}", grant.body);

    // A manual entry on the joint account, which Bob reads, never pairs with
    // Alice's hidden account: Bob would learn its amount from the badge.
    let typed_in = api
        .send(
            Req::post(
                &format!("/api/v1/accounts/{joint}/transactions"),
                json!({
                    "booking_date": "2026-03-03",
                    "amount_minor": 7_777,
                    "currency": "EUR",
                    "label": "FAKE TYPED IN",
                }),
            )
            .cookie(&alice),
        )
        .await;
    assert_eq!(typed_in.status, StatusCode::CREATED, "{:?}", typed_in.body);
    let typed_out = api
        .send(
            Req::post(
                &format!("/api/v1/accounts/{private}/transactions"),
                transaction("FAKE TYPED OUT", -7_777),
            )
            .cookie(&alice),
        )
        .await;
    assert_eq!(
        typed_out.status,
        StatusCode::CREATED,
        "{:?}",
        typed_out.body
    );
    assert!(typed_out.body["transfer"].is_null(), "{:?}", typed_out.body);

    // The joint side arrives from Alice's bank.
    let me = api.send(Req::get("/api/v1/me").cookie(&alice)).await;
    let alice_id: solde_core_domain::UserId = me.body["user"]["id"]
        .as_str()
        .expect("user id")
        .parse()
        .expect("uuid");
    let household = api
        .store
        .get_user(alice_id)
        .await
        .expect("user")
        .expect("alice")
        .household_id;
    let connection = api
        .store
        .create_connection(NewConnection {
            household_id: household,
            owner_user_id: alice_id,
            connector_id: "fake-bank".to_owned(),
            sealed_credentials: "sealed-fake-credentials".to_owned(),
            sealed_session: None,
        })
        .await
        .expect("connection");
    let day = |d: u8| solde_core_domain::Date::from_ymd(2026, 3, d).expect("valid date");
    api.store
        .ingest_transactions(
            connection.id,
            joint.parse().expect("account id"),
            vec![IncomingTransaction {
                remote_id: Some("fake-in".to_owned()),
                occurrence_index: Some(0),
                booking_date: day(3),
                value_date: None,
                amount: solde_core_domain::Money::from_minor(
                    50_000,
                    solde_core_domain::Currency::EUR,
                ),
                label: "FAKE TRANSFER IN".to_owned(),
                status: solde_core_domain::TransactionStatus::Booked,
            }],
            day(1),
            day(28),
            chrono::Utc::now(),
        )
        .await
        .expect("ingest");

    // Alice's manual outflow on her private account (only she sees it)
    // pairs with the bank row, and the creation answer already knows it.
    let out = api
        .send(
            Req::post(
                &format!("/api/v1/accounts/{private}/transactions"),
                transaction("FAKE TRANSFER OUT", -50_000),
            )
            .cookie(&alice),
        )
        .await;
    assert_eq!(out.status, StatusCode::CREATED, "{:?}", out.body);
    assert_eq!(out.body["transfer"]["counterpart"]["account_id"], joint);
    let out_id = out.body["id"].as_str().expect("id").to_owned();

    // Bob: an internal transfer, other side hidden, nothing about it.
    let listed = api
        .send(Req::get(&format!("/api/v1/accounts/{joint}/transactions")).cookie(&bob))
        .await;
    assert_eq!(listed.status, StatusCode::OK, "{:?}", listed.body);
    let row = |listed: &Value, label: &str| -> Value {
        listed
            .as_array()
            .expect("array")
            .iter()
            .find(|row| row["label"] == label)
            .cloned()
            .unwrap_or_else(|| panic!("no {label} in {listed:?}"))
    };
    assert_eq!(
        row(&listed.body, "FAKE TRANSFER IN")["transfer"],
        json!({"counterpart": null})
    );
    assert!(row(&listed.body, "FAKE TYPED IN")["transfer"].is_null());
    let text = listed.body.to_string();
    assert!(
        !text.contains(&private) && !text.contains(&out_id),
        "{text}"
    );

    // Alice: the counterpart, both ways.
    let listed = api
        .send(Req::get(&format!("/api/v1/accounts/{joint}/transactions")).cookie(&alice))
        .await;
    let inflow = row(&listed.body, "FAKE TRANSFER IN");
    assert_eq!(inflow["transfer"]["counterpart"]["account_id"], private);
    assert_eq!(inflow["transfer"]["counterpart"]["transaction_id"], out_id);
    assert_eq!(
        out.body["transfer"]["counterpart"]["transaction_id"],
        inflow["id"]
    );
    let listed = api
        .send(Req::get(&format!("/api/v1/accounts/{private}/transactions")).cookie(&alice))
        .await;
    assert_eq!(
        row(&listed.body, "FAKE TRANSFER OUT")["transfer"]["counterpart"]["account_id"],
        joint
    );
}

/// The all-transactions list: every visible account, always paged, and
/// never another member's private rows.
async fn all_transactions_follow_visibility(api: &TestApi) {
    let alice = api.setup_alice().await;
    let (bob, bob_id) = api.join_bob(&alice).await;
    let joint = api.create_account(&alice, "Joint account").await;
    let private = api.create_account(&alice, "Alice private").await;
    let bob_private = api.create_account(&bob, "Bob private").await;

    let grant = api
        .send(
            Req::new(
                Method::PUT,
                &format!("/api/v1/accounts/{joint}/access/{bob_id}"),
            )
            .cookie(&alice)
            .json(json!({"permission": "read"})),
        )
        .await;
    assert_eq!(grant.status, StatusCode::NO_CONTENT, "{:?}", grant.body);

    for (account, label, minor) in [
        (&joint, "Fake shared oldest", -100),
        (&joint, "Fake shared middle", -200),
        (&private, "Fake Alice only", -300),
        (&bob_private, "Fake Bob only", -400),
    ] {
        let created = api
            .send(
                Req::post(
                    &format!("/api/v1/accounts/{account}/transactions"),
                    transaction(label, minor),
                )
                .cookie(if account == &bob_private {
                    &bob
                } else {
                    &alice
                }),
            )
            .await;
        assert_eq!(created.status, StatusCode::CREATED, "{:?}", created.body);
    }

    let first = api
        .send(Req::get("/api/v1/transactions?limit=1").cookie(&alice))
        .await;
    assert_eq!(first.status, StatusCode::OK, "{:?}", first.body);
    assert_eq!(
        first.body["transactions"].as_array().expect("rows").len(),
        1
    );
    let cursor = first.body["next_cursor"]
        .as_str()
        .expect("a next cursor")
        .to_owned();

    let mut seen = vec![
        first.body["transactions"][0]["label"]
            .as_str()
            .expect("label")
            .to_owned(),
    ];
    let mut cursor = Some(cursor);
    while let Some(value) = cursor {
        let page = api
            .send(Req::get(&format!("/api/v1/transactions?limit=1&cursor={value}")).cookie(&alice))
            .await;
        assert_eq!(page.status, StatusCode::OK, "{:?}", page.body);
        let rows = page.body["transactions"].as_array().expect("rows");
        seen.extend(
            rows.iter()
                .map(|row| row["label"].as_str().expect("label").to_owned()),
        );
        cursor = page.body["next_cursor"].as_str().map(str::to_owned);
    }
    seen.sort();
    assert_eq!(
        seen,
        vec![
            "Fake Alice only".to_owned(),
            "Fake shared middle".to_owned(),
            "Fake shared oldest".to_owned(),
        ],
        "Alice walks every account she sees exactly once"
    );

    // Bob sees the shared row, never Alice's private one.
    let bob_list = api
        .send(Req::get("/api/v1/transactions").cookie(&bob))
        .await;
    assert_eq!(bob_list.status, StatusCode::OK);
    let labels = bob_list.body["transactions"]
        .as_array()
        .expect("rows")
        .iter()
        .map(|row| row["label"].as_str().expect("label"))
        .collect::<Vec<_>>();
    assert!(labels.contains(&"Fake shared middle"));
    assert!(labels.contains(&"Fake Bob only"));
    assert!(!labels.contains(&"Fake Alice only"));
    assert!(!bob_list.body.to_string().contains(&private));

    // A cursor belongs to its filters.
    let any_cursor = first.body["next_cursor"]
        .as_str()
        .expect("cursor")
        .to_owned();
    let mismatched = api
        .send(
            Req::get(&format!(
                "/api/v1/transactions?uncategorized=true&cursor={any_cursor}"
            ))
            .cookie(&alice),
        )
        .await;
    assert_eq!(mismatched.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(mismatched.code(), "invalid_cursor");

    // A personal category filters only for its owner, but every reader of a
    // transaction still sees the category on it.
    let created = api
        .send(
            Req::post(
                "/api/v1/categories",
                json!({"name": "Fake personal", "kind": "expense", "color": "pine"}),
            )
            .cookie(&alice),
        )
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{:?}", created.body);
    let category = created.body["id"].as_str().expect("id").to_owned();
    let listed = api
        .send(Req::get("/api/v1/transactions").cookie(&alice))
        .await;
    let row_id = |label: &str| {
        listed.body["transactions"]
            .as_array()
            .expect("rows")
            .iter()
            .find(|row| row["label"] == label)
            .and_then(|row| row["id"].as_str())
            .expect("row id")
            .to_owned()
    };
    let private_id = row_id("Fake Alice only");
    let shared_id = row_id("Fake shared middle");
    for id in [&private_id, &shared_id] {
        let categorized = api
            .send(
                Req::new(Method::PATCH, &format!("/api/v1/transactions/{id}"))
                    .cookie(&alice)
                    .json(json!({"category_id": category})),
            )
            .await;
        assert_eq!(categorized.status, StatusCode::OK, "{:?}", categorized.body);
    }

    let alice_filtered = api
        .send(Req::get(&format!("/api/v1/transactions?category_id={category}")).cookie(&alice))
        .await;
    assert_eq!(alice_filtered.status, StatusCode::OK);
    assert_eq!(
        alice_filtered.body["transactions"]
            .as_array()
            .expect("rows")
            .len(),
        2
    );

    // Bob sees Alice's personal category on the shared row, never her private
    // one, and cannot use the category as a filter.
    let bob_list = api
        .send(Req::get("/api/v1/transactions").cookie(&bob))
        .await;
    assert_eq!(bob_list.status, StatusCode::OK);
    let bob_rows = bob_list.body["transactions"].as_array().expect("rows");
    let shared_row = bob_rows
        .iter()
        .find(|row| row["id"] == shared_id.as_str())
        .expect("the shared row");
    assert_eq!(shared_row["category"]["id"], category.as_str());
    assert_eq!(shared_row["category"]["scope"], "personal");
    assert!(
        bob_rows.iter().all(|row| row["id"] != private_id.as_str()),
        "Alice's private row never reaches Bob"
    );

    let bob_filtered = api
        .send(Req::get(&format!("/api/v1/transactions?category_id={category}")).cookie(&bob))
        .await;
    assert_eq!(bob_filtered.status, StatusCode::NOT_FOUND);
    assert_eq!(bob_filtered.code(), "not_found");

    // An archived category keeps its past transactions, but is no longer
    // pickable as a filter.
    let archived = api
        .send(
            Req::post(&format!("/api/v1/categories/{category}/archive"), json!({})).cookie(&alice),
        )
        .await;
    assert_eq!(archived.status, StatusCode::OK, "{:?}", archived.body);
    let archived_filter = api
        .send(Req::get(&format!("/api/v1/transactions?category_id={category}")).cookie(&alice))
        .await;
    assert_eq!(archived_filter.status, StatusCode::NOT_FOUND);
    assert_eq!(archived_filter.code(), "not_found");

    // The booking-date range is inclusive on both ends.
    let in_range = api
        .send(
            Req::get("/api/v1/transactions?date_from=2026-03-01&date_to=2026-03-01").cookie(&alice),
        )
        .await;
    assert_eq!(in_range.status, StatusCode::OK);
    assert_eq!(
        in_range.body["transactions"]
            .as_array()
            .expect("rows")
            .len(),
        3
    );
    let out_of_range = api
        .send(Req::get("/api/v1/transactions?date_from=2026-04-01").cookie(&alice))
        .await;
    assert_eq!(out_of_range.status, StatusCode::OK);
    assert!(
        out_of_range.body["transactions"]
            .as_array()
            .expect("rows")
            .is_empty()
    );
    let backwards = api
        .send(
            Req::get("/api/v1/transactions?date_from=2026-03-31&date_to=2026-03-01").cookie(&alice),
        )
        .await;
    assert_eq!(backwards.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(backwards.code(), "invalid_date_range");
    let malformed = api
        .send(Req::get("/api/v1/transactions?date_from=yesterday").cookie(&alice))
        .await;
    assert_eq!(malformed.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(malformed.code(), "invalid_date");

    // Both filters at once, or a hand-made cursor, are refused.
    let both = api
        .send(
            Req::get(&format!(
                "/api/v1/transactions?category_id={category}&uncategorized=true"
            ))
            .cookie(&alice),
        )
        .await;
    assert_eq!(both.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(both.code(), "invalid_query");
    let forged = api
        .send(Req::get("/api/v1/transactions?cursor=not-a-cursor").cookie(&alice))
        .await;
    assert_eq!(forged.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(forged.code(), "invalid_cursor");
    // A crafted date outside years 0000-9999 is refused at the boundary,
    // never pushed into the store's date check.
    let parts: Vec<&str> = any_cursor.split('.').collect();
    let out_of_range = format!("999999999.{}.{}", parts[1], parts[2]);
    let crafted = api
        .send(Req::get(&format!("/api/v1/transactions?cursor={out_of_range}")).cookie(&alice))
        .await;
    assert_eq!(crafted.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(crafted.code(), "invalid_cursor");

    // Another member's private account never appears in the all-transactions
    // list either.
    assert!(
        !api.send(Req::get("/api/v1/transactions").cookie(&bob))
            .await
            .body
            .to_string()
            .contains("Fake Alice only")
    );
}

/// Rules: a personal rule stays private to its owner, and a shared rule's
/// preview never counts another member's private transactions.
async fn rule_preview_never_shows_private_transactions(api: &TestApi) {
    let alice = api.setup_alice().await;
    let (bob, bob_id) = api.join_bob(&alice).await;
    let private = api.create_account(&alice, "Alice private").await;
    let joint = api.create_account(&alice, "Joint account").await;

    let catalog = api
        .send(Req::get("/api/v1/categories").cookie(&alice))
        .await;
    let groceries = catalog
        .body
        .as_array()
        .expect("array")
        .iter()
        .find(|category| category["key"] == "groceries")
        .and_then(|category| category["id"].as_str())
        .expect("groceries")
        .to_owned();

    // Alice's private matching transaction and her personal rule.
    let private_row = api
        .send(
            Req::post(
                &format!("/api/v1/accounts/{private}/transactions"),
                transaction("CB CARREFOUR PRIVE", -1_000),
            )
            .cookie(&alice),
        )
        .await;
    assert_eq!(
        private_row.status,
        StatusCode::CREATED,
        "{:?}",
        private_row.body
    );
    let private_id = private_row.body["id"].as_str().expect("id").to_owned();
    let personal_rule = api
        .send(
            Req::post(
                "/api/v1/rules",
                json!({
                    "transaction_id": private_id,
                    "category_id": groceries,
                    "terms": ["carrefour"],
                    "match_mode": "any",
                    "priority": 10,
                }),
            )
            .cookie(&alice),
        )
        .await;
    assert_eq!(
        personal_rule.status,
        StatusCode::CREATED,
        "{:?}",
        personal_rule.body
    );
    assert_eq!(personal_rule.body["scope"], "personal");
    let personal_rule_id = personal_rule.body["id"].as_str().expect("id").to_owned();

    // Bob neither lists nor previews Alice's personal rule.
    let bob_rules = api.send(Req::get("/api/v1/rules").cookie(&bob)).await;
    assert_eq!(bob_rules.status, StatusCode::OK);
    assert!(!bob_rules.body.to_string().contains(&personal_rule_id));
    let refused = api
        .send(Req::get(&format!("/api/v1/rules/{personal_rule_id}/preview")).cookie(&bob))
        .await;
    assert_eq!(refused.status, StatusCode::NOT_FOUND, "{:?}", refused.body);
    assert_eq!(refused.code(), "not_found");

    // A shared account: Bob gets Write and the rule belongs to the account.
    let grant = api
        .send(
            Req::new(
                Method::PUT,
                &format!("/api/v1/accounts/{joint}/access/{bob_id}"),
            )
            .cookie(&alice)
            .json(json!({"permission": "write"})),
        )
        .await;
    assert_eq!(grant.status, StatusCode::NO_CONTENT, "{:?}", grant.body);
    let joint_private_match = api
        .send(
            Req::post(
                &format!("/api/v1/accounts/{joint}/transactions"),
                transaction("CB CARREFOUR JOINT", -2_000),
            )
            .cookie(&alice),
        )
        .await;
    assert_eq!(
        joint_private_match.status,
        StatusCode::CREATED,
        "{:?}",
        joint_private_match.body
    );
    let joint_id = joint_private_match.body["id"]
        .as_str()
        .expect("id")
        .to_owned();
    let shared_rule = api
        .send(
            Req::post(
                "/api/v1/rules",
                json!({
                    "transaction_id": joint_id,
                    "category_id": groceries,
                    "terms": ["carrefour"],
                    "match_mode": "any",
                    "priority": 10,
                }),
            )
            .cookie(&alice),
        )
        .await;
    assert_eq!(
        shared_rule.status,
        StatusCode::CREATED,
        "{:?}",
        shared_rule.body
    );
    assert_eq!(shared_rule.body["scope"], "account");
    assert_eq!(shared_rule.body["account_id"], joint.as_str());
    let shared_rule_id = shared_rule.body["id"].as_str().expect("id").to_owned();

    // Bob's preview lists the joint transaction only: never Alice's private
    // one, even though both match the rule.
    let preview = api
        .send(Req::get(&format!("/api/v1/rules/{shared_rule_id}/preview")).cookie(&bob))
        .await;
    assert_eq!(preview.status, StatusCode::OK, "{:?}", preview.body);
    let listed = preview.body["transactions"].as_array().expect("array");
    assert_eq!(listed.len(), 1, "{:?}", preview.body);
    assert_eq!(listed[0]["id"], joint_id.as_str());
    assert_eq!(listed[0]["account_id"], joint.as_str());
    assert!(!preview.body.to_string().contains(&private_id));

    // Bob may apply it.
    let applied = api
        .send(Req::post(&format!("/api/v1/rules/{shared_rule_id}/apply"), json!({})).cookie(&bob))
        .await;
    assert_eq!(applied.status, StatusCode::OK, "{:?}", applied.body);
    assert_eq!(applied.body["updated"], 1);

    // An empty or unknown word is refused.
    let invalid = api
        .send(
            Req::post(
                "/api/v1/rules",
                json!({
                    "transaction_id": joint_id,
                    "category_id": groceries,
                    "terms": ["absent"],
                    "match_mode": "any",
                    "priority": 10,
                }),
            )
            .cookie(&alice),
        )
        .await;
    assert_eq!(
        invalid.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{:?}",
        invalid.body
    );
    assert_eq!(invalid.code(), "invalid_rule_term");

    // An update cannot introduce a compound term that normalization would
    // glue into a word the label never yields.
    let compound = api
        .send(
            Req::new(Method::PATCH, &format!("/api/v1/rules/{shared_rule_id}"))
                .cookie(&alice)
                .json(json!({"terms": ["carrefour-market"]})),
        )
        .await;
    assert_eq!(
        compound.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{:?}",
        compound.body
    );
    assert_eq!(compound.code(), "invalid_rule_term");
    let simple = api
        .send(
            Req::new(Method::PATCH, &format!("/api/v1/rules/{shared_rule_id}"))
                .cookie(&alice)
                .json(json!({"terms": ["market"]})),
        )
        .await;
    assert_eq!(simple.status, StatusCode::OK, "{:?}", simple.body);
}

/// The application routes: an owner's only, secrets never echoed, and an
/// application still linked cannot be deleted. The stub backend checks
/// ownership exactly like the engine's directory methods do.
async fn bank_applications_handler_rules(api: &TestApi) {
    let alice = api.setup_alice().await;
    let (bob, _) = api.join_bob(&alice).await;
    let bearer = api.bearer_token(&alice).await;

    let created = api
        .send(
            Req::post(
                "/api/v1/bank-applications",
                json!({
                    "connector_id": "enable-banking",
                    "name": "Alice application",
                    "credential": "{\"application_id\":\"app-1\",\"private_key\":\"not-a-real-key\"}",
                }),
            )
            .cookie(&alice),
        )
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{:?}", created.body);
    let application = created.body["id"]
        .as_str()
        .expect("application id")
        .to_owned();
    assert_eq!(created.body["name"], "Alice application");
    let body = created.body.to_string();
    for forbidden in ["credential", "private_key", "sealed"] {
        assert!(
            !body.contains(forbidden),
            "the response must not echo an application credential"
        );
    }

    // A bearer token proves who asks, but never submits an application secret.
    let as_bearer = api
        .send(
            Req::post(
                "/api/v1/bank-applications",
                json!({
                    "connector_id": "enable-banking",
                    "name": "Token application",
                    "credential": "{\"application_id\":\"app-2\",\"private_key\":\"not-a-real-key\"}",
                }),
            )
            .bearer(&bearer),
        )
        .await;
    assert_eq!(as_bearer.status, StatusCode::FORBIDDEN);
    assert_eq!(as_bearer.code(), "session_required");
    let rotate = api
        .send(
            Req::new(
                Method::PUT,
                &format!("/api/v1/bank-applications/{application}/credential"),
            )
            .json(json!({"credential": "{}"}))
            .bearer(&bearer),
        )
        .await;
    assert_eq!(rotate.status, StatusCode::FORBIDDEN);
    assert_eq!(rotate.code(), "session_required");
    let banks = api
        .send(
            Req::post(
                &format!("/api/v1/bank-applications/{application}/aspsps"),
                json!({}),
            )
            .bearer(&bearer),
        )
        .await;
    assert_eq!(banks.status, StatusCode::FORBIDDEN);
    assert_eq!(banks.code(), "session_required");

    // Another member sees neither the application nor its banks, and cannot
    // attach it to a connection.
    let bob_list = api
        .send(Req::get("/api/v1/bank-applications").cookie(&bob))
        .await;
    assert_eq!(bob_list.status, StatusCode::OK);
    assert_eq!(bob_list.body, json!([]));
    let alice_list = api
        .send(Req::get("/api/v1/bank-applications").cookie(&alice))
        .await;
    assert_eq!(alice_list.status, StatusCode::OK);
    assert_eq!(alice_list.body.as_array().map(Vec::len), Some(1));
    assert!(!alice_list.body.to_string().contains("sealed"));

    let bob_delete = format!("/api/v1/bank-applications/{application}");
    let bob_delete = api
        .send(
            Req::new(Method::DELETE, &bob_delete)
                .json(json!({}))
                .cookie(&bob),
        )
        .await;
    assert_eq!(
        bob_delete.status,
        StatusCode::NOT_FOUND,
        "{:?}",
        bob_delete.body
    );
    let bob_rotate = format!("/api/v1/bank-applications/{application}/credential");
    let bob_rotate = api
        .send(
            Req::new(Method::PUT, &bob_rotate)
                .json(json!({"credential": "{}"}))
                .cookie(&bob),
        )
        .await;
    assert_eq!(
        bob_rotate.status,
        StatusCode::NOT_FOUND,
        "{:?}",
        bob_rotate.body
    );
    let bob_banks = format!("/api/v1/bank-applications/{application}/aspsps");
    let bob_banks = api
        .send(Req::post(&bob_banks, json!({})).cookie(&bob))
        .await;
    assert_eq!(
        bob_banks.status,
        StatusCode::NOT_FOUND,
        "{:?}",
        bob_banks.body
    );
    let bob_connection = api
        .send(
            Req::post(
                "/api/v1/connections",
                json!({
                    "connector_id": "enable-banking",
                    "application": application,
                    "credential": "{\"aspsp_name\":\"Fake Bank\",\"aspsp_country\":\"FR\"}",
                }),
            )
            .cookie(&bob),
        )
        .await;
    assert_eq!(
        bob_connection.status,
        StatusCode::NOT_FOUND,
        "{:?}",
        bob_connection.body
    );

    // The owner links a connection; the application is then in use.
    let connection = api
        .send(
            Req::post(
                "/api/v1/connections",
                json!({
                    "connector_id": "enable-banking",
                    "application": application,
                    "credential": "{\"aspsp_name\":\"Fake Bank\",\"aspsp_country\":\"FR\"}",
                }),
            )
            .cookie(&alice),
        )
        .await;
    assert_eq!(
        connection.status,
        StatusCode::CREATED,
        "{:?}",
        connection.body
    );
    assert_eq!(
        connection.body["application_id"].as_str(),
        Some(application.as_str())
    );
    let connection_id = connection.body["id"].as_str().expect("connection id");

    let in_use = api
        .send(
            Req::new(
                Method::DELETE,
                &format!("/api/v1/bank-applications/{application}"),
            )
            .json(json!({}))
            .cookie(&alice),
        )
        .await;
    assert_eq!(in_use.status, StatusCode::CONFLICT);
    assert_eq!(in_use.code(), "application_in_use");

    // Disconnecting it frees the application for deletion.
    let disconnected = api
        .send(
            Req::new(
                Method::DELETE,
                &format!("/api/v1/connections/{connection_id}"),
            )
            .json(json!({}))
            .cookie(&alice),
        )
        .await;
    assert_eq!(disconnected.status, StatusCode::NO_CONTENT);
    let deleted = api
        .send(
            Req::new(
                Method::DELETE,
                &format!("/api/v1/bank-applications/{application}"),
            )
            .json(json!({}))
            .cookie(&alice),
        )
        .await;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT);
    let unknown = api
        .send(
            Req::new(Method::DELETE, "/api/v1/bank-applications/not-an-id")
                .json(json!({}))
                .cookie(&alice),
        )
        .await;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND);
}

/// A desktop host runs the router in its own process and keeps the session
/// token on the Rust side: it injects a request extension instead of a cookie.
/// Two members in turn must still be isolated.
async fn desktop_session_without_cookie(api: &TestApi) {
    let alice_cookie = api.setup_alice().await;
    let alice_token = alice_cookie
        .split_once('=')
        .expect("cookie pair")
        .1
        .to_owned();

    let me = api
        .send(Req::get("/api/v1/me").desktop_session(&alice_token))
        .await;
    assert_eq!(me.status, StatusCode::OK, "{:?}", me.body);
    assert_eq!(me.body["user"]["name"], "Alice Test");

    // The extension is the credential: without it there is nothing to send.
    let anonymous = api.send(Req::get("/api/v1/me")).await;
    assert_eq!(anonymous.status, StatusCode::UNAUTHORIZED);

    let unknown_token = "0".repeat(64);
    let unknown = api
        .send(Req::get("/api/v1/me").desktop_session(&unknown_token))
        .await;
    assert_eq!(
        unknown.status,
        StatusCode::UNAUTHORIZED,
        "{:?}",
        unknown.body
    );

    // A state-changing call works without any cookie, and without the
    // `Content-Type: application/json` rule that only protects cookie auth.
    let created = api
        .send(
            Req::post(
                "/api/v1/accounts",
                json!({
                    "kind": "checking",
                    "name": "Alice private account",
                    "currency": "EUR",
                    "balance_minor": 12345,
                }),
            )
            .desktop_session(&alice_token),
        )
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{:?}", created.body);
    let account_id = created.body["id"].as_str().expect("account id").to_owned();

    // Bob joins and uses the same in-process credential shape.
    let (bob_cookie, _bob_id) = api.join_bob(&alice_cookie).await;
    let bob_token = bob_cookie
        .split_once('=')
        .expect("cookie pair")
        .1
        .to_owned();

    let bob_me = api
        .send(Req::get("/api/v1/me").desktop_session(&bob_token))
        .await;
    assert_eq!(bob_me.status, StatusCode::OK, "{:?}", bob_me.body);
    assert_eq!(bob_me.body["user"]["name"], "Bob Test");

    let bob_accounts = api
        .send(Req::get("/api/v1/accounts").desktop_session(&bob_token))
        .await;
    assert_eq!(bob_accounts.status, StatusCode::OK);
    assert!(
        !bob_accounts.body.to_string().contains(&account_id),
        "Bob must not see Alice's private account"
    );

    let direct = api
        .send(Req::get(&format!("/api/v1/accounts/{account_id}")).desktop_session(&bob_token))
        .await;
    assert_eq!(direct.status, StatusCode::NOT_FOUND);
    assert_eq!(direct.code(), "not_found");

    let transactions = api
        .send(
            Req::get(&format!("/api/v1/accounts/{account_id}/transactions"))
                .desktop_session(&bob_token),
        )
        .await;
    assert_eq!(transactions.status, StatusCode::NOT_FOUND);
    assert_eq!(transactions.code(), "not_found");

    // Logging out through the extension ends the session for good.
    let logout = api
        .send(Req::post("/api/v1/auth/logout", json!({})).desktop_session(&alice_token))
        .await;
    assert_eq!(logout.status, StatusCode::NO_CONTENT);
    let after = api
        .send(Req::get("/api/v1/me").desktop_session(&alice_token))
        .await;
    assert_eq!(after.status, StatusCode::UNAUTHORIZED);
}

async fn setup_runs_once(api: &TestApi) {
    let meta = api.send(Req::get("/api/v1/meta")).await;
    assert_eq!(meta.status, StatusCode::OK);
    assert_eq!(meta.body["api_version"], 1);
    assert_eq!(meta.body["bootstrapped"], false);
    assert!(meta.body["min_client_version"].is_string());
    // A known path with another method is a JSON 405, not an empty body.
    let wrong_method = api.send(Req::post("/api/v1/meta", json!({}))).await;
    assert_eq!(wrong_method.status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(wrong_method.code(), "method_not_allowed");

    // Without the right setup code, nobody can claim the instance.
    let fields = json!({"household_name": "Home", "name": "Mallory Test", "email": "m@example.test", "password": "mallory-fake-password"});
    let missing = api.send(Req::post("/api/v1/setup", fields)).await;
    assert_eq!(missing.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(missing.code(), "invalid_body");
    let wrong = api
        .send(Req::post(
            "/api/v1/setup",
            json!({"setup_code": "0000-0000-0000-0000", "household_name": "Home", "name": "Mallory Test", "email": "m@example.test", "password": "mallory-fake-password"}),
        ))
        .await;
    assert_eq!(wrong.status, StatusCode::UNAUTHORIZED);
    assert_eq!(wrong.code(), "invalid_setup_code");
    assert!(wrong.headers.get(header::SET_COOKIE).is_none());

    let weak = api
        .send(Req::post(
            "/api/v1/setup",
            json!({"setup_code": api.setup_code.to_lowercase(), "household_name": "Home", "name": "A", "email": "a@example.test", "password": "short"}),
        ))
        .await;
    assert_eq!(weak.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(weak.code(), "password_too_short");

    let alice = api.setup_alice().await;
    let me = api.send(Req::get("/api/v1/me").cookie(&alice)).await;
    assert_eq!(me.status, StatusCode::OK);
    assert_eq!(me.body["user"]["name"], "Alice Test");
    assert_eq!(me.body["household"]["name"], "Test home");
    assert_eq!(me.body["insecure_cookies"], false);

    let meta = api.send(Req::get("/api/v1/meta")).await;
    assert_eq!(meta.body["bootstrapped"], true);
    assert!(
        meta.body.get("insecure_cookies").is_none(),
        "only signed-in members learn the cookie setting"
    );

    let again = api
        .send(Req::post(
            "/api/v1/setup",
            json!({
                "setup_code": api.setup_code,
                "household_name": "Another home",
                "name": "Mallory Test",
                "email": "mallory@example.test",
                "password": "mallory-fake-password",
            }),
        ))
        .await;
    assert_eq!(again.status, StatusCode::CONFLICT);
    assert_eq!(again.code(), "already_bootstrapped");
}

async fn login_logout(api: &TestApi) {
    api.setup_alice().await;
    let wrong = api
        .login("alice@example.test", &fake_password(), "192.0.2.20:1")
        .await;
    assert_eq!(wrong.status, StatusCode::UNAUTHORIZED);
    assert_eq!(wrong.code(), "invalid_credentials");
    assert!(wrong.headers.get(header::SET_COOKIE).is_none());
    let unknown = api
        .login(
            "nobody@example.test",
            ALICE_PASSWORD.as_str(),
            "192.0.2.20:1",
        )
        .await;
    assert_eq!(unknown.status, StatusCode::UNAUTHORIZED);
    assert_eq!(unknown.body, wrong.body, "unknown email looks the same");

    // Emails are matched case-insensitively.
    let ok = api
        .login(
            " Alice@Example.TEST ",
            ALICE_PASSWORD.as_str(),
            "192.0.2.20:1",
        )
        .await;
    assert_eq!(ok.status, StatusCode::OK, "{:?}", ok.body);
    assert_eq!(ok.body["user"]["name"], "Alice Test");
    let cookie = ok.session();
    assert_eq!(
        api.send(Req::get("/api/v1/me").cookie(&cookie))
            .await
            .status,
        StatusCode::OK
    );
    // The plain-HTTP cookie name does not count when cookies are Secure.
    // Checked while the session is live, so a 401 shows the name is refused.
    let token = ok.session();
    let token = token.split_once('=').expect("pair").1;
    let other_name = format!("solde_session={token}");
    for (i, bad) in [
        "__Host-solde_session=",
        "__Host-solde_session=deadbeef",
        "other=1",
        other_name.as_str(),
    ]
    .into_iter()
    .enumerate()
    {
        let res = api.send(Req::get("/api/v1/me").cookie(bad)).await;
        assert_eq!(res.status, StatusCode::UNAUTHORIZED, "cookie #{i}");
    }

    let logout = api
        .send(Req::post("/api/v1/auth/logout", json!({})).cookie(&cookie))
        .await;
    assert_eq!(logout.status, StatusCode::NO_CONTENT);
    assert!(logout.set_cookie().contains("Max-Age=0"));
    let after = api.send(Req::get("/api/v1/me").cookie(&cookie)).await;
    assert_eq!(after.status, StatusCode::UNAUTHORIZED);
    assert_eq!(after.code(), "unauthorized");

    assert_eq!(
        api.send(Req::get("/api/v1/accounts")).await.status,
        StatusCode::UNAUTHORIZED
    );
}

async fn session_cookie_flags(api: &TestApi) {
    let res = api
        .send(Req::post(
            "/api/v1/setup",
            json!({
                "setup_code": api.setup_code,
                "household_name": "Test home",
                "name": "Alice Test",
                "email": "alice@example.test",
                "password": ALICE_PASSWORD.as_str(),
            }),
        ))
        .await;
    let set = res.set_cookie();
    let (pair, attributes) = set.split_once(';').expect("attributes");
    let token = pair
        .strip_prefix("__Host-solde_session=")
        .expect("cookie name");
    assert_eq!(token.len(), 64, "256-bit random token");
    assert!(token.bytes().all(|c| c.is_ascii_hexdigit()));
    let attributes: Vec<&str> = attributes.split(';').map(str::trim).collect();
    for expected in ["HttpOnly", "Secure", "SameSite=Strict", "Path=/"] {
        assert!(attributes.contains(&expected), "{expected} in {set}");
    }
    assert!(
        attributes
            .iter()
            .any(|a| a.starts_with("Max-Age=") && *a != "Max-Age=0"),
        "expires: {set}"
    );
}

#[tokio::test]
async fn insecure_cookies_drop_secure_only() {
    let config = ApiConfig {
        insecure_cookies: true,
        ..ApiConfig::default()
    };
    run(Db::Sqlite, config, async |api: &TestApi| {
        api.setup_alice().await;
        let res = api
            .login(
                "alice@example.test",
                ALICE_PASSWORD.as_str(),
                "192.0.2.30:1",
            )
            .await;
        let set = res.set_cookie();
        assert!(!set.contains("Secure"), "{set}");
        assert!(set.starts_with("solde_session="), "{set}");
        assert!(set.contains("HttpOnly") && set.contains("SameSite=Strict"));
        let cookie = res.session();
        let me = api.send(Req::get("/api/v1/me").cookie(&cookie)).await;
        assert_eq!(me.status, StatusCode::OK);
        assert_eq!(me.body["insecure_cookies"], true, "clients warn");
        assert_eq!(res.body["insecure_cookies"], true, "login answers too");
        let meta = api.send(Req::get("/api/v1/meta")).await;
        assert!(meta.body.get("insecure_cookies").is_none());
        let logout = api
            .send(Req::post("/api/v1/auth/logout", json!({})).cookie(&cookie))
            .await;
        assert!(logout.set_cookie().starts_with("solde_session=;"));
    })
    .await;
}

async fn rate_limit_ignores_forwarded_for_without_trusted_proxy(api: &TestApi) {
    api.setup_alice().await;
    for n in 0..5 {
        let spoofed = format!("198.51.100.{n}");
        let res = api
            .send(
                Req::post(
                    "/api/v1/auth/login",
                    json!({"email": "alice@example.test", "password": "wrong-password"}),
                )
                .peer("192.0.2.40:1")
                .forwarded_for(&spoofed),
            )
            .await;
        assert_eq!(res.status, StatusCode::UNAUTHORIZED);
    }
    // A sixth attempt is refused, even with the right password and a new
    // X-Forwarded-For: the header is not trusted from this peer.
    let res = api
        .send(
            Req::post(
                "/api/v1/auth/login",
                json!({"email": "alice@example.test", "password": ALICE_PASSWORD.as_str()}),
            )
            .peer("192.0.2.40:2")
            .forwarded_for("198.51.100.99"),
        )
        .await;
    assert_eq!(res.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(res.code(), "rate_limited");
    let retry: u64 = res
        .headers
        .get(header::RETRY_AFTER)
        .expect("retry-after")
        .to_str()
        .expect("ascii")
        .parse()
        .expect("seconds");
    assert!((1..=60).contains(&retry));
    // Another client is unaffected.
    let other = api
        .login(
            "alice@example.test",
            ALICE_PASSWORD.as_str(),
            "192.0.2.41:1",
        )
        .await;
    assert_eq!(other.status, StatusCode::OK);
}

#[tokio::test]
async fn rate_limit_uses_forwarded_for_from_trusted_proxy() {
    let config = ApiConfig {
        trusted_proxies: TrustedProxies::parse("10.0.0.0/8").expect("valid"),
        ..ApiConfig::default()
    };
    run(Db::Sqlite, config, async |api: &TestApi| {
        api.setup_alice().await;
        let attempt = async |client: &str| {
            api.send(
                Req::post(
                    "/api/v1/auth/login",
                    json!({"email": "alice@example.test", "password": "wrong-password"}),
                )
                .peer("10.0.0.2:1")
                .forwarded_for(client),
            )
            .await
            .status
        };
        for _ in 0..5 {
            assert_eq!(attempt("198.51.100.1").await, StatusCode::UNAUTHORIZED);
        }
        assert_eq!(attempt("198.51.100.1").await, StatusCode::TOO_MANY_REQUESTS);
        // Same proxy, another client: its own budget.
        assert_eq!(attempt("198.51.100.2").await, StatusCode::UNAUTHORIZED);
        // A client cannot escape by prepending a fake hop.
        assert_eq!(
            attempt("203.0.113.5, 198.51.100.1").await,
            StatusCode::TOO_MANY_REQUESTS
        );
    })
    .await;
}

async fn csrf_requires_json_on_cookie_writes(api: &TestApi) {
    let alice = api.setup_alice().await;
    let mut req = Req::post(
        "/api/v1/accounts",
        json!({"kind": "checking", "name": "Form post", "currency": "EUR"}),
    )
    .cookie(&alice);
    req.no_content_type = true;
    let res = api.send(req).await;
    assert_eq!(res.status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    assert_eq!(res.code(), "json_required");

    // Body-less writes need the header too.
    let account = api.create_account(&alice, "Checking").await;
    let path = format!("/api/v1/accounts/{account}");
    let res = api
        .send(Req::new(Method::DELETE, &path).cookie(&alice))
        .await;
    assert_eq!(res.status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    let res = api
        .send(
            Req::new(Method::DELETE, &path)
                .cookie(&alice)
                .json(json!({})),
        )
        .await;
    assert_eq!(res.status, StatusCode::NO_CONTENT);
    let res = api.send(Req::get(&path).cookie(&alice)).await;
    assert_eq!(res.status, StatusCode::NOT_FOUND);
}

/// AC2 at the handler level.
async fn ac2_visibility_and_permissions(api: &TestApi) {
    let alice = api.setup_alice().await;
    let (bob, bob_id) = api.join_bob(&alice).await;
    let private = api.create_account(&alice, "Alice private").await;
    let joint = api.create_account(&alice, "Joint").await;
    let bob_private = api.create_account(&bob, "Bob private").await;

    let grant = api
        .send(
            Req::new(
                Method::PUT,
                &format!("/api/v1/accounts/{joint}/access/{bob_id}"),
            )
            .cookie(&alice)
            .json(json!({"permission": "read"})),
        )
        .await;
    assert_eq!(grant.status, StatusCode::NO_CONTENT, "{:?}", grant.body);

    let res = api
        .send(
            Req::post(
                &format!("/api/v1/accounts/{private}/transactions"),
                transaction("Fake private purchase", -1250),
            )
            .cookie(&alice),
        )
        .await;
    assert_eq!(res.status, StatusCode::CREATED, "{:?}", res.body);
    let res = api
        .send(
            Req::post(
                &format!("/api/v1/accounts/{joint}/transactions"),
                transaction("Fake groceries", -4200),
            )
            .cookie(&alice),
        )
        .await;
    assert_eq!(res.status, StatusCode::CREATED);
    assert_eq!(res.body["amount_minor"], -4200);
    assert_eq!(res.body["status"], "booked");

    // Bob sees the joint account and his own, never Alice's private one.
    let list = api.send(Req::get("/api/v1/accounts").cookie(&bob)).await;
    let ids: Vec<&str> = list
        .body
        .as_array()
        .expect("array")
        .iter()
        .map(|a| a["id"].as_str().expect("id"))
        .collect();
    assert!(ids.contains(&joint.as_str()) && ids.contains(&bob_private.as_str()));
    assert!(!ids.contains(&private.as_str()));
    assert!(!list.body.to_string().contains("Alice private"));

    // Alice's private account answers 404 to Bob, like a missing one.
    for (i, path) in [
        format!("/api/v1/accounts/{private}"),
        format!("/api/v1/accounts/{private}/transactions"),
        format!("/api/v1/accounts/{private}/access"),
        "/api/v1/accounts/0190a6f0-0000-7000-8000-000000000000".to_owned(),
        "/api/v1/accounts/not-an-id".to_owned(),
    ]
    .iter()
    .enumerate()
    {
        // The index, not the path: paths carry account ids.
        let res = api.send(Req::get(path).cookie(&bob)).await;
        assert_eq!(res.status, StatusCode::NOT_FOUND, "path #{i}");
        assert_eq!(res.code(), "not_found");
    }
    let res = api
        .send(
            Req::post(
                &format!("/api/v1/accounts/{private}/transactions"),
                transaction("Sneaky", -1),
            )
            .cookie(&bob),
        )
        .await;
    assert_eq!(res.status, StatusCode::NOT_FOUND);

    // Joint: visible to both, read-only for Bob.
    let res = api
        .send(Req::get(&format!("/api/v1/accounts/{joint}")).cookie(&bob))
        .await;
    assert_eq!(res.status, StatusCode::OK);
    assert_eq!(res.body["permission"], "read");
    // No opening balance, so no current balance either.
    assert_eq!(res.body["balance_minor"], Value::Null);
    assert_eq!(res.body["current_balance_minor"], Value::Null);

    // With an opening balance, the current one follows booked transactions.
    let res = api
        .send(
            Req::post(
                "/api/v1/accounts",
                json!({"kind": "savings", "name": "Fake savings", "currency": "EUR",
                       "balance_minor": 10_000}),
            )
            .cookie(&alice),
        )
        .await;
    assert_eq!(res.status, StatusCode::CREATED, "{:?}", res.body);
    assert_eq!(res.body["current_balance_minor"], 10_000);
    let savings = res.body["id"].as_str().expect("id").to_owned();
    let res = api
        .send(
            Req::post(
                &format!("/api/v1/accounts/{savings}/transactions"),
                transaction("Fake transfer fee", -4200),
            )
            .cookie(&alice),
        )
        .await;
    assert_eq!(res.status, StatusCode::CREATED);
    let res = api
        .send(Req::get(&format!("/api/v1/accounts/{savings}")).cookie(&alice))
        .await;
    assert_eq!(res.body["balance_minor"], 10_000, "opening stays put");
    assert_eq!(res.body["current_balance_minor"], 5_800);
    let list = api.send(Req::get("/api/v1/accounts").cookie(&alice)).await;
    let listed = list
        .body
        .as_array()
        .expect("array")
        .iter()
        .find(|a| a["id"] == savings.as_str())
        .expect("listed");
    assert_eq!(listed["current_balance_minor"], 5_800);
    let res = api
        .send(Req::get(&format!("/api/v1/accounts/{savings}")).cookie(&bob))
        .await;
    assert_eq!(res.status, StatusCode::NOT_FOUND, "never shared with Bob");
    let list = api.send(Req::get("/api/v1/accounts").cookie(&bob)).await;
    assert!(!list.body.to_string().contains("Fake savings"));
    let res = api
        .send(Req::get(&format!("/api/v1/accounts/{joint}/transactions")).cookie(&bob))
        .await;
    assert_eq!(res.status, StatusCode::OK);
    assert_eq!(res.body.as_array().expect("array").len(), 1);
    assert_eq!(res.body[0]["label"], "Fake groceries");
    let res = api
        .send(
            Req::post(
                &format!("/api/v1/accounts/{joint}/transactions"),
                transaction("Bob purchase", -100),
            )
            .cookie(&bob),
        )
        .await;
    assert_eq!(res.status, StatusCode::FORBIDDEN);
    assert_eq!(res.code(), "forbidden");
    for (i, (method, path)) in [
        (Method::DELETE, format!("/api/v1/accounts/{joint}")),
        (Method::GET, format!("/api/v1/accounts/{joint}/access")),
    ]
    .into_iter()
    .enumerate()
    {
        let res = api
            .send(Req::new(method, &path).cookie(&bob).json(json!({})))
            .await;
        assert_eq!(res.status, StatusCode::FORBIDDEN, "path #{i}");
    }

    // The admin role grants no visibility: Alice cannot see Bob's account.
    let list = api.send(Req::get("/api/v1/accounts").cookie(&alice)).await;
    assert!(!list.body.to_string().contains(&bob_private));
    for (i, path) in [
        format!("/api/v1/accounts/{bob_private}"),
        format!("/api/v1/accounts/{bob_private}/transactions"),
    ]
    .iter()
    .enumerate()
    {
        let res = api.send(Req::get(path).cookie(&alice)).await;
        assert_eq!(res.status, StatusCode::NOT_FOUND, "path #{i}");
    }

    // Upgraded to Write, Bob can record transactions on the joint account.
    api.send(
        Req::new(
            Method::PUT,
            &format!("/api/v1/accounts/{joint}/access/{bob_id}"),
        )
        .cookie(&alice)
        .json(json!({"permission": "write"})),
    )
    .await;
    let res = api
        .send(
            Req::post(
                &format!("/api/v1/accounts/{joint}/transactions"),
                transaction("Bob purchase", -100),
            )
            .cookie(&bob),
        )
        .await;
    assert_eq!(res.status, StatusCode::CREATED);
    let access = api
        .send(Req::get(&format!("/api/v1/accounts/{joint}/access")).cookie(&alice))
        .await;
    assert_eq!(access.body.as_array().expect("array").len(), 2);

    // Revoked, the joint account disappears for Bob.
    let res = api
        .send(
            Req::new(
                Method::DELETE,
                &format!("/api/v1/accounts/{joint}/access/{bob_id}"),
            )
            .cookie(&alice)
            .json(json!({})),
        )
        .await;
    assert_eq!(res.status, StatusCode::NO_CONTENT);
    let res = api
        .send(Req::get(&format!("/api/v1/accounts/{joint}")).cookie(&bob))
        .await;
    assert_eq!(res.status, StatusCode::NOT_FOUND);
}

async fn bearer_tokens(api: &TestApi) {
    let alice = api.setup_alice().await;
    let created = api
        .send(
            Req::post(
                "/api/v1/tokens",
                json!({"name": "Laptop", "expires_in_days": 30}),
            )
            .cookie(&alice),
        )
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{:?}", created.body);
    let secret = created.body["secret"].as_str().expect("secret").to_owned();
    let token_id = created.body["token"]["id"].as_str().expect("id").to_owned();
    api.secret(&solde_services::hash_token(&secret));
    assert!(created.body["token"]["expires_at"].is_string());

    let me = api.send(Req::get("/api/v1/me").bearer(&secret)).await;
    assert_eq!(me.status, StatusCode::OK);
    assert_eq!(me.body["user"]["name"], "Alice Test");
    let account = api
        .send(
            Req::post(
                "/api/v1/accounts",
                json!({"kind": "savings", "name": "Via token", "currency": "EUR"}),
            )
            .bearer(&secret),
        )
        .await;
    assert_eq!(account.status, StatusCode::CREATED);

    // A token can neither mint tokens nor invite members.
    let res = api
        .send(Req::post("/api/v1/tokens", json!({"name": "Child"})).bearer(&secret))
        .await;
    assert_eq!(res.status, StatusCode::FORBIDDEN);
    assert_eq!(res.code(), "session_required");
    let res = api
        .send(Req::post("/api/v1/invitations", json!({"role": "admin"})).bearer(&secret))
        .await;
    assert_eq!(res.status, StatusCode::FORBIDDEN);
    assert_eq!(res.code(), "session_required");

    // Listed without its secret, with its last use.
    let list = api.send(Req::get("/api/v1/tokens").cookie(&alice)).await;
    assert_eq!(list.body.as_array().expect("array").len(), 1);
    assert!(!list.body.to_string().contains(&secret));
    assert!(list.body[0]["last_used_at"].is_string());

    // An invalid Authorization header is refused, never ignored in favour
    // of the cookie.
    for bad in ["Bearer nope", "Basic abc", "Bearer"] {
        let res = api
            .router
            .clone()
            .oneshot(
                Request::get("/api/v1/me")
                    .header(header::AUTHORIZATION, bad)
                    .header(header::COOKIE, &alice)
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED, "{bad}");
    }

    let res = api
        .send(
            Req::new(Method::DELETE, &format!("/api/v1/tokens/{token_id}"))
                .cookie(&alice)
                .json(json!({})),
        )
        .await;
    assert_eq!(res.status, StatusCode::NO_CONTENT);
    let res = api.send(Req::get("/api/v1/me").bearer(&secret)).await;
    assert_eq!(res.status, StatusCode::UNAUTHORIZED);
    let res = api
        .send(
            Req::new(Method::DELETE, &format!("/api/v1/tokens/{token_id}"))
                .cookie(&alice)
                .json(json!({})),
        )
        .await;
    assert_eq!(res.status, StatusCode::NOT_FOUND);
}

async fn invitation_flow(api: &TestApi) {
    let alice = api.setup_alice().await;
    let (bob, _) = api.join_bob(&alice).await;

    // Members cannot invite or list invitations.
    let res = api
        .send(Req::post("/api/v1/invitations", json!({"role": "member"})).cookie(&bob))
        .await;
    assert_eq!(res.status, StatusCode::FORBIDDEN);
    let res = api.send(Req::get("/api/v1/invitations").cookie(&bob)).await;
    assert_eq!(res.status, StatusCode::FORBIDDEN);

    let invite = api
        .send(Req::post("/api/v1/invitations", json!({"role": "admin"})).cookie(&alice))
        .await;
    assert_eq!(invite.status, StatusCode::CREATED);
    assert_eq!(invite.body["invitation"]["role"], "admin");
    let token = invite.body["token"].as_str().expect("token").to_owned();
    api.secret(&solde_services::hash_token(&token));

    let list = api
        .send(Req::get("/api/v1/invitations").cookie(&alice))
        .await;
    assert_eq!(list.status, StatusCode::OK);
    assert_eq!(list.body.as_array().expect("array").len(), 2);
    assert!(!list.body.to_string().contains(&token), "token shown once");

    let accept = |token: String, email: &'static str, password: &'static str| {
        Req::post(
            "/api/v1/invitations/accept",
            json!({"token": token, "name": "Carol Test", "email": email, "password": password}),
        )
        .peer("192.0.2.50:1")
    };
    let res = api
        .send(accept(
            "0".repeat(64),
            "carol@example.test",
            "carol-fake-password",
        ))
        .await;
    assert_eq!(res.status, StatusCode::NOT_FOUND);
    let res = api
        .send(accept(token.clone(), "carol@example.test", "short"))
        .await;
    assert_eq!(res.code(), "password_too_short");
    let res = api
        .send(accept(
            token.clone(),
            "bob@example.test",
            "carol-fake-password",
        ))
        .await;
    assert_eq!(res.status, StatusCode::CONFLICT);
    assert_eq!(res.code(), "email_taken");
    let res = api
        .send(accept(
            token.clone(),
            "carol@example.test",
            "carol-fake-password",
        ))
        .await;
    assert_eq!(res.status, StatusCode::CREATED, "{:?}", res.body);
    assert_eq!(res.body["user"]["role"], "admin");
    let carol = res.session();
    api.secret("carol-fake-password");
    let res = api
        .send(accept(
            token.clone(),
            "carol2@example.test",
            "carol-fake-password",
        ))
        .await;
    assert_eq!(res.status, StatusCode::NOT_FOUND, "used tokens are gone");

    let users = api.send(Req::get("/api/v1/users").cookie(&carol)).await;
    let names: Vec<&str> = users
        .body
        .as_array()
        .expect("array")
        .iter()
        .map(|u| u["name"].as_str().expect("name"))
        .collect();
    assert_eq!(names, ["Alice Test", "Bob Test", "Carol Test"]);
    let list = api
        .send(Req::get("/api/v1/invitations").cookie(&alice))
        .await;
    assert!(
        list.body
            .as_array()
            .expect("array")
            .iter()
            .all(|i| i["accepted_at"].is_string())
    );
}

async fn invitation_revoke(api: &TestApi) {
    let alice = api.setup_alice().await;
    let (bob, _) = api.join_bob(&alice).await;
    let invite = api
        .send(Req::post("/api/v1/invitations", json!({"role": "member"})).cookie(&alice))
        .await;
    assert_eq!(invite.status, StatusCode::CREATED);
    let token = invite.body["token"].as_str().expect("token").to_owned();
    api.secret(&solde_services::hash_token(&token));
    let id = invite.body["invitation"]["id"]
        .as_str()
        .expect("id")
        .to_owned();
    let path = format!("/api/v1/invitations/{id}");

    // Members cannot revoke.
    let res = api
        .send(Req::new(Method::DELETE, &path).json(json!({})).cookie(&bob))
        .await;
    assert_eq!(res.status, StatusCode::FORBIDDEN);
    assert_eq!(res.code(), "forbidden");

    let res = api
        .send(
            Req::new(Method::DELETE, &path)
                .json(json!({}))
                .cookie(&alice),
        )
        .await;
    assert_eq!(res.status, StatusCode::NO_CONTENT, "{:?}", res.body);
    // The revoked token no longer works.
    let res = api
        .send(
            Req::post(
                "/api/v1/invitations/accept",
                json!({"token": token, "name": "Carol Test", "email": "carol@example.test", "password": "carol-fake-password"}),
            )
            .peer("192.0.2.60:1"),
        )
        .await;
    assert_eq!(res.status, StatusCode::NOT_FOUND);
    assert!(res.headers.get(header::SET_COOKIE).is_none());
    let res = api
        .send(
            Req::new(Method::DELETE, &path)
                .json(json!({}))
                .cookie(&alice),
        )
        .await;
    assert_eq!(res.status, StatusCode::NOT_FOUND, "revoked twice");
    let res = api
        .send(
            Req::new(Method::DELETE, "/api/v1/invitations/not-an-id")
                .json(json!({}))
                .cookie(&alice),
        )
        .await;
    assert_eq!(res.status, StatusCode::NOT_FOUND);

    // Bob's invitation was used: it cannot be revoked.
    let list = api
        .send(Req::get("/api/v1/invitations").cookie(&alice))
        .await;
    let invitations = list.body.as_array().expect("array");
    assert_eq!(invitations.len(), 1, "the revoked one is gone");
    let used = invitations[0]["id"].as_str().expect("id");
    let res = api
        .send(
            Req::new(Method::DELETE, &format!("/api/v1/invitations/{used}"))
                .json(json!({}))
                .cookie(&alice),
        )
        .await;
    assert_eq!(res.status, StatusCode::CONFLICT);
    assert_eq!(res.code(), "invitation_accepted");
    // `accept` is still a POST-only path, not an invitation id.
    let res = api
        .send(
            Req::new(Method::DELETE, "/api/v1/invitations/accept")
                .json(json!({}))
                .cookie(&alice),
        )
        .await;
    assert_eq!(res.status, StatusCode::METHOD_NOT_ALLOWED);
}

async fn account_edit(api: &TestApi) {
    let alice = api.setup_alice().await;
    let (bob, bob_id) = api.join_bob(&alice).await;
    let private = api.create_account(&alice, "Alice private").await;
    let joint = api.create_account(&alice, "Joint").await;
    let res = api
        .send(
            Req::new(
                Method::PUT,
                &format!("/api/v1/accounts/{joint}/access/{bob_id}"),
            )
            .json(json!({"permission": "write"}))
            .cookie(&alice),
        )
        .await;
    assert_eq!(res.status, StatusCode::NO_CONTENT);
    let path = format!("/api/v1/accounts/{private}");

    // No opening balance yet: the current balance is unknown.
    let res = api.send(Req::get(&path).cookie(&alice)).await;
    assert!(res.body["current_balance_minor"].is_null());
    let res = api
        .send(
            Req::post(
                &format!("/api/v1/accounts/{private}/transactions"),
                transaction("Fake grocer", -2_550),
            )
            .cookie(&alice),
        )
        .await;
    assert_eq!(res.status, StatusCode::CREATED);

    let res = api
        .send(
            Req::new(Method::PATCH, &path)
                .json(json!({"name": " Alice main ", "balance_minor": 10_000}))
                .cookie(&alice),
        )
        .await;
    assert_eq!(res.status, StatusCode::OK, "{:?}", res.body);
    assert_eq!(res.body["name"], "Alice main");
    assert_eq!(res.body["balance_minor"], 10_000);
    assert_eq!(res.body["current_balance_minor"], 10_000 - 2_550);
    assert_eq!(res.body["permission"], "owner");

    // Omitted fields stay; `null` clears the balance.
    let res = api
        .send(
            Req::new(Method::PATCH, &path)
                .json(json!({"balance_minor": null}))
                .cookie(&alice),
        )
        .await;
    assert_eq!(res.status, StatusCode::OK);
    assert_eq!(res.body["name"], "Alice main");
    assert!(res.body["balance_minor"].is_null());
    assert!(res.body["current_balance_minor"].is_null());
    let res = api
        .send(
            Req::new(Method::PATCH, &path)
                .json(json!({"balance_minor": -500}))
                .cookie(&alice),
        )
        .await;
    assert_eq!(res.body["name"], "Alice main");
    assert_eq!(res.body["current_balance_minor"], -500 - 2_550);
    let listed = api.send(Req::get("/api/v1/accounts").cookie(&alice)).await;
    let mine = listed
        .body
        .as_array()
        .expect("array")
        .iter()
        .find(|a| a["id"] == private.as_str())
        .expect("listed")
        .clone();
    assert_eq!(mine["current_balance_minor"], -3_050, "the list follows");

    // Validation, as at creation; the IBAN and currency cannot change.
    for (body, code) in [
        (json!({"name": "  "}), "empty_name"),
        (
            json!({"balance_minor": 9_007_199_254_740_992_i64}),
            "amount_out_of_range",
        ),
        (json!({"iban": FAKE_IBAN}), "invalid_body"),
        (json!({"currency": "USD"}), "invalid_body"),
        (json!({"balance_minor": 1.5}), "invalid_body"),
        (json!({"name": null}), "invalid_body"),
    ] {
        let res = api
            .send(Req::new(Method::PATCH, &path).json(body).cookie(&alice))
            .await;
        assert_eq!(res.status, StatusCode::UNPROCESSABLE_ENTITY, "{code}");
        assert_eq!(res.code(), code);
    }
    let mut no_type = Req::new(Method::PATCH, &path)
        .json(json!({"name": "Sneaky"}))
        .cookie(&alice);
    no_type.no_content_type = true;
    let res = api.send(no_type).await;
    assert_eq!(res.status, StatusCode::UNSUPPORTED_MEDIA_TYPE, "CSRF rule");

    // A write sharer sees the joint account but cannot edit it.
    let res = api
        .send(
            Req::new(Method::PATCH, &format!("/api/v1/accounts/{joint}"))
                .json(json!({"name": "Bob's"}))
                .cookie(&bob),
        )
        .await;
    assert_eq!(res.status, StatusCode::FORBIDDEN);
    // Alice's private account answers Bob exactly like a missing one.
    let hidden = api
        .send(
            Req::new(Method::PATCH, &path)
                .json(json!({"name": "Taken over", "balance_minor": 1}))
                .cookie(&bob),
        )
        .await;
    let unknown = api
        .send(
            Req::new(
                Method::PATCH,
                &format!("/api/v1/accounts/{}", uuid::Uuid::now_v7()),
            )
            .json(json!({"name": "Taken over", "balance_minor": 1}))
            .cookie(&bob),
        )
        .await;
    assert_eq!(hidden.status, StatusCode::NOT_FOUND);
    assert_eq!(hidden.body, unknown.body);
    let res = api.send(Req::get(&path).cookie(&alice)).await;
    assert_eq!(res.body["name"], "Alice main", "unchanged by Bob");
    assert_eq!(res.body["balance_minor"], -500);

    // Being an admin grants no access: Alice cannot edit Bob's private
    // account, and learns nothing about it.
    let bob_private = api.create_account(&bob, "Bob private").await;
    let bob_path = format!("/api/v1/accounts/{bob_private}");
    let edit = json!({"name": "Taken over", "balance_minor": 1});
    let hidden = api
        .send(
            Req::new(Method::PATCH, &bob_path)
                .json(edit.clone())
                .cookie(&alice),
        )
        .await;
    let unknown = api
        .send(
            Req::new(
                Method::PATCH,
                &format!("/api/v1/accounts/{}", uuid::Uuid::now_v7()),
            )
            .json(edit)
            .cookie(&alice),
        )
        .await;
    assert_eq!(hidden.status, StatusCode::NOT_FOUND);
    assert_eq!(hidden.body, unknown.body);
    let res = api.send(Req::get(&bob_path).cookie(&bob)).await;
    assert_eq!(res.body["name"], "Bob private", "unchanged by the admin");
    assert!(res.body["balance_minor"].is_null());
}

async fn last_owner_and_validation(api: &TestApi) {
    let alice = api.setup_alice().await;
    let me = api.send(Req::get("/api/v1/me").cookie(&alice)).await;
    let alice_id = me.body["user"]["id"].as_str().expect("id").to_owned();
    let account = api.create_account(&alice, "Checking").await;

    let res = api
        .send(
            Req::new(
                Method::DELETE,
                &format!("/api/v1/accounts/{account}/access/{alice_id}"),
            )
            .cookie(&alice)
            .json(json!({})),
        )
        .await;
    assert_eq!(res.status, StatusCode::CONFLICT);
    assert_eq!(res.code(), "last_owner");
    let res = api
        .send(
            Req::new(
                Method::PUT,
                &format!("/api/v1/accounts/{account}/access/{alice_id}"),
            )
            .cookie(&alice)
            .json(json!({"permission": "read"})),
        )
        .await;
    assert_eq!(res.code(), "last_owner");

    let iban = json!({"kind": "checking", "name": "A", "currency": "EUR", "iban": FAKE_IBAN});
    let res = api
        .send(Req::post("/api/v1/accounts", iban.clone()).cookie(&alice))
        .await;
    assert_eq!(res.status, StatusCode::CREATED);
    let res = api
        .send(Req::post("/api/v1/accounts", iban).cookie(&alice))
        .await;
    assert_eq!(res.status, StatusCode::CONFLICT);
    assert_eq!(res.code(), "duplicate_iban");

    let path = format!("/api/v1/accounts/{account}/transactions");
    for (body, status, code) in [
        (
            json!({"kind": "checking", "name": " ", "currency": "EUR"}),
            StatusCode::UNPROCESSABLE_ENTITY,
            "empty_name",
        ),
        (
            json!({"kind": "checking", "name": "X", "currency": "euro"}),
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_currency",
        ),
        (
            json!({"kind": "spaceship", "name": "X", "currency": "EUR"}),
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_body",
        ),
        (
            json!({"kind": "checking", "name": "X", "currency": "EUR", "iban": "FR76 0000 0000 0000 0000 0000 001"}),
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_iban",
        ),
        (
            json!({"kind": "checking", "name": "X", "currency": "EUR", "balance_minor": 9_007_199_254_740_992_i64}),
            StatusCode::UNPROCESSABLE_ENTITY,
            "amount_out_of_range",
        ),
    ] {
        let res = api
            .send(Req::post("/api/v1/accounts", body).cookie(&alice))
            .await;
        assert_eq!((res.status, res.code()), (status, code));
    }
    for (body, code) in [
        (
            json!({"booking_date": "2026-13-01", "amount_minor": 1, "currency": "EUR", "label": "X"}),
            "invalid_date",
        ),
        (
            json!({"booking_date": "2026-01-01", "amount_minor": 1, "currency": "USD", "label": "X"}),
            "currency_mismatch",
        ),
        (
            json!({"booking_date": "2026-01-01", "amount_minor": 1, "currency": "EUR", "label": ""}),
            "empty_label",
        ),
        (
            json!({"booking_date": "2026-01-01", "amount_minor": -9_007_199_254_740_992_i64, "currency": "EUR", "label": "X"}),
            "amount_out_of_range",
        ),
    ] {
        let res = api.send(Req::post(&path, body).cookie(&alice)).await;
        assert_eq!(res.status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(res.code(), code);
    }
    let res = api
        .send(Req::get(&format!("{path}?limit=0")).cookie(&alice))
        .await;
    assert_eq!(res.code(), "invalid_limit");
    let res = api
        .send(Req::get(&format!("{path}?limit=abc")).cookie(&alice))
        .await;
    assert_eq!(res.code(), "invalid_query");

    // Malformed JSON never echoes the input.
    let res = api
        .router
        .clone()
        .oneshot(
            Request::post("/api/v1/auth/login")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(format!(
                    "{{\"password\": \"{}\"",
                    ALICE_PASSWORD.as_str()
                )))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    let body = res.into_body().collect().await.expect("body").to_bytes();
    assert!(!String::from_utf8_lossy(&body).contains(ALICE_PASSWORD.as_str()));
}

/// Bob learns nothing from an IBAN Alice holds privately: he gets the same
/// answer as for an unused one, and only Alice sees a duplicate.
async fn iban_duplicates_never_leak(api: &TestApi) {
    let alice = api.setup_alice().await;
    let (bob, _) = api.join_bob(&alice).await;
    let create = |name: &str, iban: &str| json!({"kind": "checking", "name": name, "currency": "EUR", "iban": iban});
    let res = api
        .send(Req::post("/api/v1/accounts", create("Alice private", FAKE_IBAN)).cookie(&alice))
        .await;
    assert_eq!(res.status, StatusCode::CREATED, "{:?}", res.body);

    let taken = api
        .send(
            Req::post(
                "/api/v1/accounts",
                create("Bob copy", "fr7600000000000000000000000"),
            )
            .cookie(&bob),
        )
        .await;
    let unused = api
        .send(
            Req::post(
                "/api/v1/accounts",
                create("Bob other", "FR76 0000 0000 0000 0000 0000 097"),
            )
            .cookie(&bob),
        )
        .await;
    assert_eq!(taken.status, StatusCode::CREATED, "{:?}", taken.body);
    assert_eq!(unused.status, taken.status);
    let shape = |body: &Value| {
        body.as_object()
            .expect("object")
            .keys()
            .cloned()
            .collect::<Vec<_>>()
    };
    assert_eq!(shape(&taken.body), shape(&unused.body));
    assert_eq!(taken.body["permission"], unused.body["permission"]);

    let again = api
        .send(Req::post("/api/v1/accounts", create("Again", FAKE_IBAN)).cookie(&alice))
        .await;
    assert_eq!(again.status, StatusCode::CONFLICT);
    assert_eq!(again.code(), "duplicate_iban");
}

/// Accounts and transactions carry the ISO 4217 decimals of their
/// currency, which the web app uses instead of the browser's (CLDR) ones.
async fn minor_digits_follow_iso_4217(api: &TestApi) {
    let alice = api.setup_alice().await;
    for (currency, digits, minor) in [
        ("EUR", 2, -1250),
        ("HUF", 2, -150_000),
        ("IQD", 3, -1500),
        ("JPY", 0, -500),
    ] {
        let account = api
            .send(
                Req::post(
                    "/api/v1/accounts",
                    json!({"kind": "checking", "name": currency, "currency": currency, "balance_minor": 12_345}),
                )
                .cookie(&alice),
            )
            .await;
        assert_eq!(account.status, StatusCode::CREATED, "{currency}");
        assert_eq!(account.body["minor_digits"], digits, "{currency}");
        let id = account.body["id"].as_str().expect("id");
        let path = format!("/api/v1/accounts/{id}/transactions");
        let created = api
            .send(
                Req::post(
                    &path,
                    json!({"booking_date": "2026-03-01", "amount_minor": minor, "currency": currency, "label": "Fake shop"}),
                )
                .cookie(&alice),
            )
            .await;
        assert_eq!(created.status, StatusCode::CREATED, "{:?}", created.body);
        assert_eq!(created.body["minor_digits"], digits, "{currency}");
        let listed = api.send(Req::get(&path).cookie(&alice)).await;
        assert_eq!(listed.body[0]["minor_digits"], digits);
        assert_eq!(listed.body[0]["amount_minor"], minor);
    }
}

async fn categories_and_personal_privacy(api: &TestApi) {
    let alice = api.setup_alice().await;
    let (bob, bob_id) = api.join_bob(&alice).await;
    let joint = api.create_account(&alice, "Joint").await;

    // The default catalog is seeded and household-wide.
    let catalog = api
        .send(Req::get("/api/v1/categories").cookie(&alice))
        .await;
    assert_eq!(catalog.status, StatusCode::OK);
    let entries = catalog.body.as_array().expect("array");
    assert!(entries.len() >= 10, "{:?}", catalog.body);
    assert!(
        entries
            .iter()
            .all(|category| category["scope"] == "household")
    );
    assert!(
        entries
            .iter()
            .any(|category| category["key"] == "groceries")
    );
    assert!(!catalog.body.to_string().contains("personal"));

    // Alice's personal category is not offered to Bob.
    let created = api
        .send(
            Req::post(
                "/api/v1/categories",
                json!({"name": "Vinted sale", "kind": "income", "color": "teal"}),
            )
            .cookie(&alice),
        )
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{:?}", created.body);
    assert_eq!(created.body["scope"], "personal");
    let personal = created.body["id"].as_str().expect("id").to_owned();
    let bob_list = api.send(Req::get("/api/v1/categories").cookie(&bob)).await;
    assert!(!bob_list.body.to_string().contains(&personal));

    // A category chosen on a shared account is visible to Bob.
    let grant = api
        .send(
            Req::new(
                Method::PUT,
                &format!("/api/v1/accounts/{joint}/access/{bob_id}"),
            )
            .cookie(&alice)
            .json(json!({"permission": "write"})),
        )
        .await;
    assert_eq!(grant.status, StatusCode::NO_CONTENT, "{:?}", grant.body);
    let mut body = transaction("Fake sale", 2_500);
    body["category_id"] = json!(personal);
    let booked = api
        .send(
            Req::post(
                &format!("/api/v1/accounts/{joint}/transactions"),
                body.clone(),
            )
            .cookie(&alice),
        )
        .await;
    assert_eq!(booked.status, StatusCode::CREATED, "{:?}", booked.body);
    assert_eq!(booked.body["category"]["id"], personal.as_str());
    let seen = api
        .send(Req::get(&format!("/api/v1/accounts/{joint}/transactions")).cookie(&bob))
        .await;
    assert_eq!(seen.body[0]["category"]["id"], personal.as_str());
    assert_eq!(seen.body[0]["category"]["scope"], "personal");
    assert!(seen.body[0]["category"]["owner_user_id"].is_string());

    // Bob can see it on the transaction but cannot pick or change it.
    let copy = api
        .send(Req::post(&format!("/api/v1/accounts/{joint}/transactions"), body).cookie(&bob))
        .await;
    assert_eq!(copy.status, StatusCode::NOT_FOUND, "{:?}", copy.body);
    assert_eq!(copy.code(), "not_found");
    let transaction_id = booked.body["id"].as_str().expect("id").to_owned();
    let recategorize = api
        .send(
            Req::new(
                Method::PATCH,
                &format!("/api/v1/transactions/{transaction_id}"),
            )
            .cookie(&bob)
            .json(json!({"category_id": personal})),
        )
        .await;
    assert_eq!(recategorize.status, StatusCode::NOT_FOUND);
    assert_eq!(recategorize.code(), "not_found");

    // Members neither create household categories nor promote.
    let shared = api
        .send(
            Req::post(
                "/api/v1/categories",
                json!({"name": "Shared", "kind": "expense", "color": "pine", "shared": true}),
            )
            .cookie(&bob),
        )
        .await;
    assert_eq!(shared.status, StatusCode::FORBIDDEN, "{:?}", shared.body);
    let promote = api
        .send(
            Req::post(
                &format!("/api/v1/categories/{personal}/promote"),
                json!({"transaction_id": transaction_id}),
            )
            .cookie(&bob),
        )
        .await;
    assert_eq!(promote.status, StatusCode::FORBIDDEN);

    // A transaction that does not use the category cannot be the source.
    let wrong_source = api
        .send(
            Req::post(
                &format!("/api/v1/categories/{personal}/promote"),
                json!({"transaction_id": "0190a6f0-0000-7000-8000-000000000000"}),
            )
            .cookie(&alice),
        )
        .await;
    assert_eq!(wrong_source.status, StatusCode::NOT_FOUND);

    // The admin promotes it in place, so Bob may now pick it.
    let promoted = api
        .send(
            Req::post(
                &format!("/api/v1/categories/{personal}/promote"),
                json!({"transaction_id": transaction_id}),
            )
            .cookie(&alice),
        )
        .await;
    assert_eq!(promoted.status, StatusCode::OK, "{:?}", promoted.body);
    assert_eq!(promoted.body["id"], personal.as_str());
    assert_eq!(promoted.body["scope"], "household");
    let bob_list = api.send(Req::get("/api/v1/categories").cookie(&bob)).await;
    assert!(bob_list.body.to_string().contains(&personal));

    // Archiving hides it from the pickers, never from the transaction.
    let archived = api
        .send(
            Req::post(&format!("/api/v1/categories/{personal}/archive"), json!({})).cookie(&alice),
        )
        .await;
    assert_eq!(archived.status, StatusCode::OK, "{:?}", archived.body);
    assert_eq!(archived.body["archived"], true);
    let bob_list = api.send(Req::get("/api/v1/categories").cookie(&bob)).await;
    assert!(!bob_list.body.to_string().contains(&personal));
    let seen = api
        .send(Req::get(&format!("/api/v1/accounts/{joint}/transactions")).cookie(&bob))
        .await;
    assert_eq!(seen.body[0]["category"]["id"], personal.as_str());
    assert_eq!(seen.body[0]["category"]["archived"], true);

    // Restoring offers it again, with the same id.
    let restored = api
        .send(
            Req::post(&format!("/api/v1/categories/{personal}/restore"), json!({})).cookie(&alice),
        )
        .await;
    assert_eq!(restored.status, StatusCode::OK, "{:?}", restored.body);
    assert_eq!(restored.body["id"], personal.as_str());
    assert_eq!(restored.body["archived"], false);
    let bob_list = api.send(Req::get("/api/v1/categories").cookie(&bob)).await;
    assert!(bob_list.body.to_string().contains(&personal));
}

async fn setup_is_rate_limited(api: &TestApi) {
    let attempt = async |peer: &str, code: &str| {
        api.send(
            Req::post(
                "/api/v1/setup",
                json!({"setup_code": code, "household_name": "Home", "name": "Mallory Test", "email": "m@example.test", "password": "mallory-fake-password"}),
            )
            .peer(peer),
        )
        .await
    };
    for n in 0..5 {
        let res = attempt("192.0.2.60:1", &format!("0000-0000-0000-000{n}")).await;
        assert_eq!(res.code(), "invalid_setup_code");
    }
    // Even the right code is refused once the budget is spent.
    let res = attempt("192.0.2.60:2", &api.setup_code).await;
    assert_eq!(res.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(res.code(), "rate_limited");
    let res = attempt("192.0.2.61:1", &api.setup_code).await;
    assert_eq!(res.status, StatusCode::CREATED, "{:?}", res.body);
}

// --- Property: random households never leak, over HTTP -----------------

/// Tiny deterministic PRNG (xorshift64*), as in the services tests.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0 | 1;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, bound: u64) -> usize {
        usize::try_from(self.next() % bound).expect("small bound")
    }
}

/// Households in the HTTP sweep: 256 on SQLite, fewer on PostgreSQL, where
/// each case costs a round trip per request (the full 256-case sweep runs
/// on both backends at services level).
const SWEEP_CASES_SQLITE: u64 = 256;
const SWEEP_CASES_POSTGRES: u64 = 64;
const PERMISSIONS: [&str; 3] = ["read", "write", "owner"];
const SWEEP_HASH: &str = "$argon2id$v=19$m=19456,t=2,p=1$ZmFrZXNhbHQ$ZmFrZWhhc2hmb3J0ZXN0cw";

/// AC2 through the HTTP router: random households and grants, then every
/// member's `GET /accounts` must return exactly the accounts the model
/// says they were granted, and every other account must answer 404 on
/// `GET /accounts/{id}` and `GET /accounts/{id}/transactions`.
///
/// Members and their sessions are seeded through services (with a fixed
/// fake password hash and minted session tokens, so no Argon2 runs);
/// accounts, transactions, grants and revocations go through the API. Each
/// case is a fresh household on an empty database (one household per
/// instance): a new in-memory SQLite database, or the PostgreSQL schema
/// emptied. 256 cases on SQLite and 64 on PostgreSQL (see
/// [`SWEEP_CASES_POSTGRES`]); the 256-case sweep runs on both backends at
/// services level in `crates/services/tests/authorization.rs`.
async fn http_random_households(db: Db) {
    // How often each branch ran: [invisible, visible].
    let mut seen = [0_u32; 2];
    let mut previous: Option<TestApi> = None;
    let cases = match db {
        Db::Sqlite => SWEEP_CASES_SQLITE,
        Db::Postgres => SWEEP_CASES_POSTGRES,
    };
    for case in 0..cases {
        let api = match (db, previous.take()) {
            // Emptying the schema is much faster than a new one per case.
            (Db::Postgres, Some(api)) => {
                api.truncate().await;
                api
            }
            (_, done) => {
                if let Some(done) = done {
                    done.finish().await;
                }
                let Some(api) = TestApi::open(db, ApiConfig::default()).await else {
                    return;
                };
                api
            }
        };
        http_one_household(&api, case, &mut seen).await;
        previous = Some(api);
    }
    if let Some(api) = previous {
        api.finish().await;
    }
    assert!(seen.iter().all(|&count| count > 0), "weak sweep: {seen:?}");
}

async fn http_one_household(api: &TestApi, case: u64, seen: &mut [u32; 2]) {
    use solde_services::{NewMemberInput, Viewer};

    let store = &*api.store;
    let now = chrono::Utc::now();
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15 ^ case.wrapping_mul(0xD1B5_4A32_D192_ED03));
    let member = |i: usize| NewMemberInput {
        name: format!("Member {i}"),
        email: format!("member{i}@example.test"),
        password_hash: SWEEP_HASH.to_owned(),
    };
    let (_, admin) = solde_services::bootstrap(store, "Test home", member(0))
        .await
        .expect("bootstrap");
    let admin_viewer = Viewer::load(store, admin.id).await.expect("admin");
    let mut users = vec![admin.id];
    for i in 1..=rng.below(4) {
        let role = if rng.below(3) == 0 {
            solde_core_domain::Role::Admin
        } else {
            solde_core_domain::Role::Member
        };
        let invite = solde_services::create_invitation(store, &admin_viewer, role, now)
            .await
            .expect("invite");
        let user = solde_services::accept_invitation(store, invite.token.expose(), member(i), now)
            .await
            .expect("accept");
        users.push(user.id);
    }
    let mut cookies = Vec::new();
    for &user in &users {
        let opened = solde_services::open_session(store, user, now)
            .await
            .expect("session");
        let token = opened.token.expose().to_owned();
        api.secret(&solde_services::hash_token(&token));
        api.secret(&token);
        cookies.push(format!("{}={token}", solde_api::SESSION_COOKIE));
    }

    // Model: (account, member index) -> permission.
    let mut model: BTreeMap<(String, usize), &str> = BTreeMap::new();
    let mut accounts = Vec::new();
    for i in 0..rng.below(6) {
        let owner = rng.below(users.len() as u64);
        let res = api
            .send(
                Req::post(
                    "/api/v1/accounts",
                    json!({"kind": "checking", "name": format!("Account {i}"), "currency": "EUR"}),
                )
                .cookie(&cookies[owner]),
            )
            .await;
        assert_eq!(res.status, StatusCode::CREATED, "case {case}");
        let id = res.body["id"].as_str().expect("id").to_owned();
        let res = api
            .send(
                Req::post(
                    &format!("/api/v1/accounts/{id}/transactions"),
                    transaction("Seed", -100),
                )
                .cookie(&cookies[owner]),
            )
            .await;
        assert_eq!(res.status, StatusCode::CREATED, "case {case}");
        model.insert((id.clone(), owner), "owner");
        accounts.push((id, owner));
    }
    for (id, owner) in &accounts {
        for (other, user) in users.iter().enumerate() {
            if other == *owner || rng.below(2) == 0 {
                continue;
            }
            let permission = PERMISSIONS[rng.below(3)];
            let path = format!("/api/v1/accounts/{id}/access/{user}");
            let res = api
                .send(
                    Req::new(Method::PUT, &path)
                        .cookie(&cookies[*owner])
                        .json(json!({"permission": permission})),
                )
                .await;
            assert_eq!(res.status, StatusCode::NO_CONTENT, "case {case}");
            model.insert((id.clone(), other), permission);
            if rng.below(4) == 0 {
                let res = api
                    .send(
                        Req::new(Method::DELETE, &path)
                            .cookie(&cookies[*owner])
                            .json(json!({})),
                    )
                    .await;
                assert_eq!(res.status, StatusCode::NO_CONTENT, "case {case}");
                model.remove(&(id.clone(), other));
            }
        }
    }

    for (index, cookie) in cookies.iter().enumerate() {
        let expected: BTreeMap<&str, &str> = model
            .iter()
            .filter(|((_, user), _)| *user == index)
            .map(|((id, _), permission)| (id.as_str(), *permission))
            .collect();
        let list = api.send(Req::get("/api/v1/accounts").cookie(cookie)).await;
        assert_eq!(list.status, StatusCode::OK, "case {case}");
        let listed: BTreeMap<&str, &str> = list
            .body
            .as_array()
            .expect("array")
            .iter()
            .map(|a| {
                (
                    a["id"].as_str().expect("id"),
                    a["permission"].as_str().expect("permission"),
                )
            })
            .collect();
        assert_eq!(listed, expected, "case {case}: list differs from grants");

        let visible: BTreeSet<&str> = expected.keys().copied().collect();
        for (id, _) in &accounts {
            let account = api
                .send(Req::get(&format!("/api/v1/accounts/{id}")).cookie(cookie))
                .await;
            let transactions = api
                .send(Req::get(&format!("/api/v1/accounts/{id}/transactions")).cookie(cookie))
                .await;
            if visible.contains(id.as_str()) {
                seen[1] += 1;
                assert_eq!(account.status, StatusCode::OK, "case {case}");
                assert_eq!(transactions.status, StatusCode::OK, "case {case}");
            } else {
                seen[0] += 1;
                for res in [&account, &transactions] {
                    assert_eq!(res.status, StatusCode::NOT_FOUND, "case {case}: leaked");
                    assert_eq!(res.code(), "not_found");
                }
            }
        }
    }
}

#[tokio::test]
async fn http_random_households_sqlite() {
    http_random_households(Db::Sqlite).await;
}

#[tokio::test]
async fn http_random_households_postgres() {
    http_random_households(Db::Postgres).await;
}

// --- Consent callbacks -------------------------------------------------

/// A fake engine: records the callbacks it receives and answers as told.
struct FakeConsent {
    result: Result<(), FacadeError>,
    calls: AtomicUsize,
}

impl ConsentCallback for FakeConsent {
    fn complete_redirect<'a>(
        &'a self,
        _connector_id: &'a str,
        _query: solde_sync_facade::SecretString,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), FacadeError>> + Send + 'a>>
    {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move { self.result })
    }
}

/// The consent callback comes back from another origin: it needs no session,
/// and every failure answers the same neutral 404.
#[tokio::test]
async fn the_consent_callback_is_public_and_neutral() {
    let consent = Arc::new(FakeConsent {
        result: Ok(()),
        calls: AtomicUsize::new(0),
    });
    let config = ApiConfig {
        consent: Some(Arc::clone(&consent) as Arc<dyn ConsentCallback>),
        ..ApiConfig::default()
    };
    let api = TestApi::open(Db::Sqlite, config).await.expect("api");
    let received = api
        .send(Req::get(
            "/api/v1/connectors/enable-banking/callback?code=fake-code&state=fake-state",
        ))
        .await;
    assert_eq!(received.status, StatusCode::OK, "{:?}", received.body);
    assert_eq!(received.body["status"], "received");
    assert_eq!(consent.calls.load(Ordering::SeqCst), 1);

    // A state the engine does not know: the same answer as an unknown path,
    // with no detail about why.
    let refusing = Arc::new(FakeConsent {
        result: Err(FacadeError::NotFound),
        calls: AtomicUsize::new(0),
    });
    let config = ApiConfig {
        consent: Some(Arc::clone(&refusing) as Arc<dyn ConsentCallback>),
        ..ApiConfig::default()
    };
    let api = TestApi::open(Db::Sqlite, config).await.expect("api");
    let unknown = api
        .send(Req::get("/api/v1/connectors/other/callback?state=nope"))
        .await;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND);
    assert_eq!(unknown.code(), "not_found");

    // No engine wired at all: still a JSON 404, never the web app.
    let bare = TestApi::open(Db::Sqlite, ApiConfig::default())
        .await
        .expect("api");
    let unwired = bare
        .send(Req::get(
            "/api/v1/connectors/enable-banking/callback?state=nope",
        ))
        .await;
    assert_eq!(unwired.status, StatusCode::NOT_FOUND);
    assert_eq!(unwired.code(), "not_found");
}

// --- Manual benchmark --------------------------------------------------

/// Manual benchmark, not part of CI: p95 of a 100-row page of
/// `GET /transactions` over 50,000 transactions, for a warm first page, the
/// uncategorized filter, a date range and a deep page (~10,000 rows in).
/// It runs in-process against a local database, so it measures the route,
/// not network or a cold cache.
///
/// ```sh
/// cargo test --release -p solde-api --test http bench_all_transactions_ \
///   -- --ignored --nocapture
/// ```
#[ignore = "manual 50,000-row benchmark"]
#[tokio::test]
async fn bench_all_transactions_sqlite() {
    let Some(api) = TestApi::open(Db::Sqlite, Default::default()).await else {
        return;
    };
    bench_all_transactions(&api).await;
    api.finish().await;
}

/// The same benchmark on PostgreSQL; skipped without
/// `SOLDE_TEST_DATABASE_URL`, like every other PostgreSQL test.
#[ignore = "manual 50,000-row benchmark"]
#[tokio::test]
async fn bench_all_transactions_postgres() {
    let Some(api) = TestApi::open(Db::Postgres, Default::default()).await else {
        return;
    };
    bench_all_transactions(&api).await;
    api.finish().await;
}

async fn bench_all_transactions(api: &TestApi) {
    let alice = api.setup_alice().await;
    let account = api.create_account(&alice, "Fake benchmark account").await;
    let me = api.send(Req::get("/api/v1/me").cookie(&alice)).await;
    let user: UserId = me.body["user"]["id"]
        .as_str()
        .expect("user id")
        .parse()
        .expect("user id");
    let household: HouseholdId = me.body["household"]["id"]
        .as_str()
        .expect("household id")
        .parse()
        .expect("household id");
    let account_id: AccountId = account.parse().expect("account id");
    let connection = api
        .store
        .create_connection(NewConnection {
            household_id: household,
            owner_user_id: user,
            connector_id: "fake-bank".to_owned(),
            sealed_credentials: "sealed-fake-credentials".to_owned(),
            sealed_session: None,
        })
        .await
        .expect("connection");

    let start = Date::from_ymd(2024, 1, 1).expect("date");
    let covered = start.checked_add_days(700).expect("date");
    let rows: Vec<IncomingTransaction> = (0..50_000)
        .map(|i| IncomingTransaction {
            remote_id: Some(format!("bench-{i}")),
            occurrence_index: Some(0),
            booking_date: start.checked_add_days(i % 700).expect("booking date"),
            value_date: None,
            amount: Money::from_minor(-(1_000 + i64::from(i)), Currency::EUR),
            label: format!("Fake benchmark {i}"),
            status: TransactionStatus::Booked,
        })
        .collect();
    let seeding = std::time::Instant::now();
    api.store
        .ingest_transactions(
            connection.id,
            account_id,
            rows,
            start,
            covered,
            chrono::Utc::now(),
        )
        .await
        .expect("seed");
    println!("seeded 50,000 rows in {:?}", seeding.elapsed());

    page_p95(api, &alice, "any", "").await;
    page_p95(api, &alice, "uncategorized", "&uncategorized=true").await;
    page_p95(
        api,
        &alice,
        "date range",
        "&date_from=2024-10-01&date_to=2025-06-30",
    )
    .await;

    // A page deep in the walk: follow 100 cursors, then time that page.
    let mut cursor: Option<String> = None;
    for _ in 0..100 {
        let path = match &cursor {
            Some(value) => format!(
                "/api/v1/transactions?limit=100&cursor={}",
                query_value(value)
            ),
            None => "/api/v1/transactions?limit=100".to_owned(),
        };
        let res = api.send(Req::get(&path).cookie(&alice)).await;
        assert_eq!(res.status, StatusCode::OK, "{:?}", res.body);
        cursor = res.body["next_cursor"].as_str().map(str::to_owned);
        if cursor.is_none() {
            break;
        }
    }
    if let Some(deep) = cursor {
        let query = format!("&cursor={}", query_value(&deep));
        page_p95(api, &alice, "deep page", &query).await;
    }
}

/// Percent-encodes one query value. Cursors only carry ASCII, but encoding
/// keeps the benchmark honest if their alphabet ever changes.
fn query_value(text: &str) -> String {
    let mut encoded = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

/// Times `rounds` identical 100-row requests and prints p50/p95/max.
async fn page_p95(api: &TestApi, alice: &str, label: &str, query: &str) {
    let path = format!("/api/v1/transactions?limit=100{query}");
    let mut times = Vec::with_capacity(30);
    for _ in 0..30 {
        let began = std::time::Instant::now();
        let res = api.send(Req::get(&path).cookie(alice)).await;
        times.push(began.elapsed());
        assert_eq!(res.status, StatusCode::OK, "{:?}", res.body);
    }
    times.sort();
    let rank = (times.len() * 95).div_ceil(100);
    println!(
        "{label}: p50={:?} p95={:?} max={:?}",
        times[times.len() / 2],
        times[rank - 1],
        times.last().expect("times")
    );
}
