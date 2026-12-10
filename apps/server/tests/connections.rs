// SPDX-License-Identifier: AGPL-3.0-or-later
//! The bank connection API end to end: the real router and sync engine,
//! syncing the demo Fake Bank (offline fixtures), on every backend.
//!
//! - SQLite runs on a file (so the database can be read back byte for byte).
//! - PostgreSQL runs when `SOLDE_TEST_DATABASE_URL` points at a database the
//!   tests may create schemas in; each test gets its own schema, dropped at
//!   the end. Without the variable the PostgreSQL tests pass after printing
//!   why they skipped, except under CI (`CI` set), where they fail.
//!
//! The credential and the 2FA answer carry the repository's test canary
//! (`CANARY-7f3a9c`). Every response body, every server-sent event, every
//! log line and the whole database are checked not to contain it. All names,
//! emails and passwords are fake.

use std::io;
use std::path::PathBuf;
use std::str::FromStr as _;
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Method, Request, StatusCode, header};
use chrono::Utc;
use http_body_util::BodyExt as _;
use serde_json::{Value, json};
use solde_api::{ApiConfig, SetupCode, SyncBackend};
use solde_services::Store;
use solde_sync::{MasterKey, RegistryConnectors, SyncConfig, SyncEngine};
use sqlx::Row as _;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use tower::ServiceExt as _;

const PG_URL_VAR: &str = "SOLDE_TEST_DATABASE_URL";
/// The repository's test canary (see `crates/secrets/tests/canary.rs`).
const CANARY: &str = "CANARY-7f3a9c";

/// Fake passwords, random per run.
static ALICE_PASSWORD: LazyLock<String> = LazyLock::new(|| uuid::Uuid::now_v7().to_string());
static BOB_PASSWORD: LazyLock<String> = LazyLock::new(|| uuid::Uuid::now_v7().to_string());

// --- Logs -------------------------------------------------------------

#[derive(Clone, Default)]
struct LogBuffer(Arc<Mutex<Vec<u8>>>);

impl io::Write for LogBuffer {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.lock().expect("log buffer").extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Every log line of this test process, at every level.
fn logs() -> &'static LogBuffer {
    static LOGS: OnceLock<LogBuffer> = OnceLock::new();
    LOGS.get_or_init(|| {
        let buffer = LogBuffer::default();
        let writer = buffer.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_max_level(tracing::Level::TRACE)
            .with_writer(move || writer.clone())
            .finish();
        // Another test of this process may have installed it first.
        let _ = tracing::subscriber::set_global_default(subscriber);
        buffer
    })
}

// --- Harness ----------------------------------------------------------

#[derive(Clone, Copy)]
enum Db {
    Sqlite,
    Postgres,
}

enum Database {
    Sqlite(PathBuf),
    Postgres(Box<PgConnectOptions>, String),
}

struct TestServer {
    router: Router,
    store: Arc<dyn Store>,
    engine: Arc<SyncEngine>,
    setup_code: String,
    database: Database,
    /// Every response body and every event stream, as text.
    seen: Mutex<Vec<String>>,
}

struct Res {
    status: StatusCode,
    body: Value,
}

impl Res {
    fn code(&self) -> &str {
        self.body["code"].as_str().unwrap_or("")
    }
}

/// How a request authenticates.
#[derive(Clone, Copy)]
enum As<'a> {
    Nobody,
    Cookie(&'a str),
    Bearer(&'a str),
}

/// An obviously fake master key: bytes 0..32, built at run time so no
/// key-shaped literal sits in the source.
fn fake_key() -> MasterKey {
    use base64::Engine as _;
    let text = base64::engine::general_purpose::STANDARD.encode((0u8..32).collect::<Vec<u8>>());
    MasterKey::from_base64(&text).expect("valid key")
}

impl TestServer {
    async fn open(db: Db, challenge_timeout: Duration) -> Option<Self> {
        logs();
        let (store, database) = match db {
            Db::Sqlite => {
                let dir = std::env::temp_dir()
                    .join(format!("solde-connections-{}", uuid::Uuid::now_v7()));
                std::fs::create_dir_all(&dir).expect("temp dir");
                let url = format!("sqlite://{}", dir.join("solde.db").display());
                let store = solde_services::connect(&url).await.expect("open sqlite");
                (store, Database::Sqlite(dir))
            }
            Db::Postgres => {
                let Ok(url) = std::env::var(PG_URL_VAR) else {
                    assert!(
                        std::env::var_os("CI").is_none(),
                        "{PG_URL_VAR} must be set in CI: PostgreSQL tests may not skip there"
                    );
                    eprintln!("skipping PostgreSQL connection test: {PG_URL_VAR} is not set");
                    return None;
                };
                let base = PgConnectOptions::from_str(&url).expect("valid SOLDE_TEST_DATABASE_URL");
                let schema = format!("solde_conn_{}", uuid::Uuid::now_v7().simple());
                run_pg(&base, &format!("CREATE SCHEMA {schema}")).await;
                let separator = if url.contains('?') { '&' } else { '?' };
                let store_url = format!("{url}{separator}options=-c%20search_path%3D{schema}");
                let store = solde_services::connect(&store_url)
                    .await
                    .expect("connect postgres");
                (store, Database::Postgres(Box::new(base), schema))
            }
        };
        let engine = Arc::new(SyncEngine::new(
            Arc::clone(&store),
            &fake_key(),
            1,
            Arc::new(RegistryConnectors::new()),
            SyncConfig {
                challenge_timeout,
                ..SyncConfig::with_worker("api-test")
            },
        ));
        let code = SetupCode::generate().expect("random");
        let setup_code = code.expose().to_owned();
        let sync: Arc<dyn SyncBackend> = engine.clone();
        let router = solde_server::app(
            Arc::clone(&store),
            ApiConfig {
                setup_code: Some(code),
                ..ApiConfig::default()
            },
            solde_server::WebAssets::placeholder(),
            Some(sync),
        )
        .expect("app");
        Some(TestServer {
            router,
            store,
            engine,
            setup_code,
            database,
            seen: Mutex::default(),
        })
    }

    fn request(
        &self,
        method: Method,
        path: &str,
        who: As<'_>,
        body: Option<Value>,
    ) -> Request<Body> {
        let mut builder = Request::builder().method(method).uri(path);
        match who {
            As::Nobody => {}
            As::Cookie(cookie) => builder = builder.header(header::COOKIE, cookie),
            As::Bearer(token) => {
                builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
            }
        }
        let body = match body {
            Some(value) => {
                builder = builder.header(header::CONTENT_TYPE, "application/json");
                Body::from(value.to_string())
            }
            None => Body::empty(),
        };
        let mut request = builder.body(body).expect("request");
        request
            .extensions_mut()
            .insert(ConnectInfo(std::net::SocketAddr::from((
                [192, 0, 2, 10],
                40000,
            ))));
        request
    }

    async fn send(&self, method: Method, path: &str, who: As<'_>, body: Option<Value>) -> Res {
        let request = self.request(method.clone(), path, who, body);
        // State-changing cookie requests must say JSON (CSRF rule), even
        // without a body.
        let request = if !matches!(method, Method::GET)
            && !request.headers().contains_key(header::CONTENT_TYPE)
        {
            let (mut parts, body) = request.into_parts();
            parts.headers.insert(
                header::CONTENT_TYPE,
                "application/json".parse().expect("header"),
            );
            Request::from_parts(parts, body)
        } else {
            request
        };
        let response = self
            .router
            .clone()
            .oneshot(request)
            .await
            .expect("response");
        let status = response.status();
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes();
        let text = String::from_utf8(bytes.to_vec()).expect("utf-8");
        self.seen.lock().expect("seen").push(text.clone());
        let body = if text.is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&text).expect("JSON body")
        };
        if status.is_client_error() || status.is_server_error() {
            // Errors stay generic: a code and a fixed message, nothing else.
            let keys: Vec<_> = body.as_object().expect("error object").keys().collect();
            assert_eq!(keys, ["code", "message"], "{text}");
        }
        Res { status, body }
    }

    async fn get(&self, path: &str, who: As<'_>) -> Res {
        self.send(Method::GET, path, who, None).await
    }

    async fn post(&self, path: &str, who: As<'_>, body: Value) -> Res {
        self.send(Method::POST, path, who, Some(body)).await
    }

    async fn put(&self, path: &str, who: As<'_>, body: Value) -> Res {
        self.send(Method::PUT, path, who, Some(body)).await
    }

    /// Opens `GET /api/v1/events` and checks its first event is `ready`.
    async fn events(&self, who: As<'_>) -> Events {
        let response = self
            .router
            .clone()
            .oneshot(self.request(Method::GET, "/api/v1/events", who, None))
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response
                .headers()
                .get(header::CONTENT_TYPE)
                .map(|v| v.as_bytes()),
            Some(&b"text/event-stream"[..])
        );
        let mut events = Events {
            body: response.into_body(),
            buffer: String::new(),
            raw: String::new(),
        };
        let (name, data) = events.next(Duration::from_secs(2)).await.expect("ready");
        assert_eq!(name, "ready");
        assert_eq!(data, json!({"type": "ready"}));
        events
    }

    /// Runs one due job in the background, as the scheduler would.
    fn run_jobs(&self) -> tokio::task::JoinHandle<()> {
        let engine = Arc::clone(&self.engine);
        tokio::spawn(async move {
            engine.poll_once(Utc::now()).await.expect("poll");
        })
    }

    /// Bootstraps Alice (admin) and lets Bob join; returns their cookies.
    async fn household(&self) -> (String, String) {
        let response = self
            .router
            .clone()
            .oneshot(self.request(
                Method::POST,
                "/api/v1/setup",
                As::Nobody,
                Some(json!({
                    "setup_code": self.setup_code,
                    "household_name": "Test home",
                    "name": "Alice Test",
                    "email": "alice@example.test",
                    "password": ALICE_PASSWORD.as_str(),
                })),
            ))
            .await
            .expect("setup");
        assert_eq!(response.status(), StatusCode::CREATED);
        let alice = cookie(&response);
        let invite = self
            .post(
                "/api/v1/invitations",
                As::Cookie(&alice),
                json!({"role": "member"}),
            )
            .await;
        assert_eq!(invite.status, StatusCode::CREATED, "{:?}", invite.body);
        let response = self
            .router
            .clone()
            .oneshot(self.request(
                Method::POST,
                "/api/v1/invitations/accept",
                As::Nobody,
                Some(json!({
                    "token": invite.body["token"],
                    "name": "Bob Test",
                    "email": "bob@example.test",
                    "password": BOB_PASSWORD.as_str(),
                })),
            ))
            .await
            .expect("accept");
        assert_eq!(response.status(), StatusCode::CREATED);
        (alice, cookie(&response))
    }

    /// Alice's connection to the demo bank, with the canary in its password.
    async fn connect_fake_bank(&self, alice: &str) -> String {
        let created = self
            .post(
                "/api/v1/connections",
                As::Cookie(alice),
                json!({"connector_id": "fake-bank", "credential": credential()}),
            )
            .await;
        assert_eq!(created.status, StatusCode::CREATED, "{:?}", created.body);
        created.body["id"].as_str().expect("id").to_owned()
    }

    /// Checks that nothing anyone could read holds the canary, then drops the
    /// database.
    async fn finish(self, streams: &[&Events]) {
        let mut seen = self.seen.lock().expect("seen").clone();
        seen.extend(streams.iter().map(|events| events.raw.clone()));
        for text in &seen {
            assert!(
                !text.contains(CANARY),
                "a response or event leaked the canary"
            );
        }
        let logs = String::from_utf8_lossy(&logs().0.lock().expect("logs")).into_owned();
        assert!(!logs.contains(CANARY), "a log line leaked the canary");
        let Self {
            router,
            store,
            engine,
            database,
            ..
        } = self;
        drop(router);
        drop(engine);
        drop(store);
        match database {
            Database::Sqlite(dir) => {
                // The whole database, write-ahead log included, byte for byte.
                for file in ["solde.db", "solde.db-wal"] {
                    if let Ok(bytes) = std::fs::read(dir.join(file)) {
                        assert!(
                            !bytes.windows(CANARY.len()).any(|w| w == CANARY.as_bytes()),
                            "{file} holds the canary in the clear"
                        );
                    }
                }
                let _ = std::fs::remove_dir_all(dir);
            }
            Database::Postgres(base, schema) => {
                let dump = pg_dump(&base, &schema).await;
                assert!(
                    !dump.contains(CANARY),
                    "a table holds the canary in the clear"
                );
                run_pg(&base, &format!("DROP SCHEMA {schema} CASCADE")).await;
            }
        }
    }
}

fn cookie(response: &axum::response::Response) -> String {
    response
        .headers()
        .get(header::SET_COOKIE)
        .expect("set-cookie")
        .to_str()
        .expect("ascii")
        .split(';')
        .next()
        .expect("pair")
        .to_owned()
}

/// The Fake Bank's credential blob, with the canary in the password.
fn credential() -> String {
    json!({"username": "jane.doe", "password": format!("pw-{CANARY}")}).to_string()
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

/// Every row of every table of the schema, as JSON text.
async fn pg_dump(base: &PgConnectOptions, schema: &str) -> String {
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(base.clone())
        .await
        .expect("connect to the test database");
    let tables = sqlx::query(
        "SELECT table_name::text AS name FROM information_schema.tables WHERE table_schema = $1",
    )
    .bind(schema)
    .fetch_all(&pool)
    .await
    .expect("tables");
    let mut dump = String::new();
    for table in tables {
        let name: String = table.get("name");
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT row_to_json(t)::text AS row FROM {schema}.\"{name}\" t"
        )))
        .fetch_all(&pool)
        .await
        .expect("rows");
        for row in rows {
            dump.push_str(&row.get::<String, _>("row"));
            dump.push('\n');
        }
    }
    pool.close().await;
    dump
}

/// A server-sent event stream being read.
struct Events {
    body: Body,
    buffer: String,
    /// Everything received, for the canary check.
    raw: String,
}

impl Events {
    /// The next event (`event` name and JSON `data`), or `None` when nothing
    /// arrives within `wait`. Keep-alive comments are skipped.
    async fn next(&mut self, wait: Duration) -> Option<(String, Value)> {
        let deadline = Instant::now() + wait;
        loop {
            if let Some(end) = self.buffer.find("\n\n") {
                let block: String = self.buffer.drain(..end + 2).collect();
                let mut name = None;
                let mut data = String::new();
                for line in block.lines() {
                    if let Some(value) = line.strip_prefix("event:") {
                        name = Some(value.trim().to_owned());
                    } else if let Some(value) = line.strip_prefix("data:") {
                        data.push_str(value.trim_start());
                    }
                }
                if let Some(name) = name {
                    let data: Value = serde_json::from_str(&data).expect("JSON data");
                    assert_eq!(data["type"], name.as_str(), "event name equals type");
                    return Some((name, data));
                }
                continue;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            let frame = tokio::time::timeout(left, self.body.frame()).await.ok()??;
            if let Ok(bytes) = frame.expect("frame").into_data() {
                let text = String::from_utf8(bytes.to_vec()).expect("utf-8");
                self.raw.push_str(&text);
                self.buffer.push_str(&text);
            }
        }
    }

    /// Reads events until one named `name` arrives; returns it and those
    /// before it.
    async fn until(&mut self, name: &str, wait: Duration) -> (Value, Vec<(String, Value)>) {
        let deadline = Instant::now() + wait;
        let mut before = Vec::new();
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let Some((got, data)) = self.next(left).await else {
                panic!("no `{name}` event within {wait:?}; got {before:?}");
            };
            if got == name {
                return (data, before);
            }
            before.push((got, data));
        }
    }
}

macro_rules! on_backends {
    ($($name:ident),* $(,)?) => {
        mod sqlite {
            $(#[tokio::test(flavor = "multi_thread")] async fn $name() {
                super::$name(super::Db::Sqlite).await;
            })*
        }
        mod postgres {
            $(#[tokio::test(flavor = "multi_thread")] async fn $name() {
                super::$name(super::Db::Postgres).await;
            })*
        }
    };
}

on_backends!(
    connection_routes_honour_ownership,
    interactive_sync_raises_a_challenge_over_sse,
    an_unanswered_challenge_needs_user_action,
);

/// The default five-minute challenge timeout.
const FIVE_MINUTES: Duration = Duration::from_secs(5 * 60);

// --- Scenarios --------------------------------------------------------

/// Every connection route: who may call it, what it refuses, and that
/// another member always gets the same `404` as for an unknown id.
async fn connection_routes_honour_ownership(db: Db) {
    let Some(server) = TestServer::open(db, FIVE_MINUTES).await else {
        return;
    };
    let (alice_cookie, bob_cookie) = server.household().await;
    let (alice, bob) = (As::Cookie(&alice_cookie), As::Cookie(&bob_cookie));
    let token = server
        .post("/api/v1/tokens", alice, json!({"name": "Script"}))
        .await;
    assert_eq!(token.status, StatusCode::CREATED);
    let token = token.body["secret"].as_str().expect("secret").to_owned();
    let script = As::Bearer(&token);
    let unknown = uuid::Uuid::now_v7().to_string();

    // Signed out: nothing.
    for path in [
        "/api/v1/connectors",
        "/api/v1/connections",
        "/api/v1/events",
        &format!("/api/v1/sync-jobs/{unknown}"),
    ] {
        let res = server.get(path, As::Nobody).await;
        assert_eq!(res.status, StatusCode::UNAUTHORIZED, "{path}");
    }

    // The connectors on offer, with the fields of their form.
    let connectors = server.get("/api/v1/connectors", alice).await;
    assert_eq!(connectors.status, StatusCode::OK);
    let fake = connectors
        .body
        .as_array()
        .expect("list")
        .iter()
        .find(|c| c["id"] == "fake-bank")
        .expect("the demo bank")
        .clone();
    assert_eq!(fake["credential_fields"][0]["name"], "username");
    assert_eq!(fake["credential_fields"][0]["kind"], "text");
    assert_eq!(fake["credential_fields"][0]["required"], true);
    assert!(fake["credential_fields"][0]["constraints"].is_object());
    assert_eq!(fake["credential_fields"][1]["kind"], "secret");
    // The connector declares its setup flow; the app never guesses it.
    assert_eq!(fake["setup_flow"], "fake-bank");

    // Creating: a browser session, a known connector, a matching credential.
    let res = server
        .post(
            "/api/v1/connections",
            script,
            json!({"connector_id": "fake-bank", "credential": credential()}),
        )
        .await;
    assert_eq!(
        (res.status, res.code()),
        (StatusCode::FORBIDDEN, "session_required")
    );
    let res = server
        .post(
            "/api/v1/connections",
            alice,
            json!({"connector_id": "no-such-bank", "credential": credential()}),
        )
        .await;
    assert_eq!(
        (res.status, res.code()),
        (StatusCode::UNPROCESSABLE_ENTITY, "unknown_connector")
    );
    for bad in [
        json!({"username": "jane.doe"}).to_string(),
        json!({"username": "jane.doe", "password": "", "extra": CANARY}).to_string(),
        format!("not json {CANARY}"),
    ] {
        let res = server
            .post(
                "/api/v1/connections",
                alice,
                json!({"connector_id": "fake-bank", "credential": bad}),
            )
            .await;
        assert_eq!(
            (res.status, res.code()),
            (StatusCode::UNPROCESSABLE_ENTITY, "invalid_credential")
        );
    }
    let res = server
        .post(
            "/api/v1/connections",
            alice,
            json!({"connector_id": "fake-bank", "credential": {"password": CANARY}}),
        )
        .await;
    assert_eq!(
        (res.status, res.code()),
        (StatusCode::UNPROCESSABLE_ENTITY, "invalid_body")
    );
    assert!(
        server
            .get("/api/v1/connections", alice)
            .await
            .body
            .as_array()
            .expect("list")
            .is_empty(),
        "a refused connection stores nothing"
    );

    let id = server.connect_fake_bank(&alice_cookie).await;
    let base = format!("/api/v1/connections/{id}");
    let view = server.get(&base, alice).await;
    assert_eq!(view.status, StatusCode::OK);
    assert_eq!(view.body["connector_id"], "fake-bank");
    assert_eq!(view.body["source"], "direct");
    assert_eq!(view.body["schedule"]["interval_seconds"], 21_600);
    assert_eq!(view.body["schedule"]["enabled"], true);
    assert_eq!(view.body["active_job"], Value::Null);
    assert_eq!(view.body["challenge"], Value::Null);
    assert_eq!(view.body["needs_user_action"], false);
    assert_eq!(view.body["proposal"], Value::Null);
    assert!(view.body.get("credential").is_none());

    // Listing: the owner's connections only; reading through a token works.
    assert_eq!(
        server.get("/api/v1/connections", script).await.body[0]["id"],
        id.as_str()
    );
    assert_eq!(server.get("/api/v1/connections", bob).await.body, json!([]));

    // Another member, an unknown id and a malformed id: the same 404.
    for path in [
        base.clone(),
        format!("/api/v1/connections/{unknown}"),
        "/api/v1/connections/x".to_owned(),
    ] {
        let who = if path == base { bob } else { alice };
        for (method, sub, body) in [
            (Method::GET, "", None),
            (Method::GET, "/challenge", None),
            (
                Method::PUT,
                "/schedule",
                Some(json!({"interval_seconds": 7200, "enabled": true})),
            ),
            (Method::PUT, "/source", Some(json!({"source": "direct"}))),
            (
                Method::PUT,
                "/credential",
                Some(json!({"credential": credential()})),
            ),
            (Method::POST, "/sync", None),
            (Method::POST, "/proposal/accept", None),
            (Method::POST, "/proposal/dismiss", None),
            (Method::DELETE, "", None),
        ] {
            let res = server
                .send(method.clone(), &format!("{path}{sub}"), who, body)
                .await;
            assert_eq!(
                (res.status, res.code()),
                (StatusCode::NOT_FOUND, "not_found"),
                "{method} {path}{sub}"
            );
        }
    }

    // The schedule.
    let res = server
        .put(
            &format!("{base}/schedule"),
            alice,
            json!({"interval_seconds": 60, "enabled": true}),
        )
        .await;
    assert_eq!(
        (res.status, res.code()),
        (StatusCode::UNPROCESSABLE_ENTITY, "invalid_interval")
    );
    let res = server
        .put(
            &format!("{base}/schedule"),
            alice,
            json!({"interval_seconds": 7200, "enabled": false}),
        )
        .await;
    assert_eq!(res.status, StatusCode::OK);
    assert_eq!(res.body["schedule"]["interval_seconds"], 7200);
    assert_eq!(res.body["schedule"]["enabled"], false);

    // The source: the rules of ADR-0001.
    let res = server
        .put(
            &format!("{base}/source"),
            alice,
            json!({"source": "direct"}),
        )
        .await;
    assert_eq!(
        (res.status, res.code()),
        (StatusCode::CONFLICT, "source_already_active")
    );
    let res = server
        .put(
            &format!("{base}/source"),
            alice,
            json!({"source": "enable_banking"}),
        )
        .await;
    assert_eq!(
        (res.status, res.code()),
        (StatusCode::CONFLICT, "enable_banking_required")
    );
    for action in ["accept", "dismiss"] {
        let res = server
            .post(&format!("{base}/proposal/{action}"), alice, json!({}))
            .await;
        assert_eq!(
            (res.status, res.code()),
            (StatusCode::CONFLICT, "no_proposal"),
            "{action}"
        );
    }
    // The direct connector broke (as a failed sync would record it).
    let connection = id.parse().expect("connection id");
    assert!(
        server
            .store
            .set_direct_broken_since(connection, Some(Utc::now()))
            .await
            .expect("broken")
    );
    let view = server.get(&base, alice).await;
    assert_eq!(view.body["proposal"]["offer"], "set_up");
    let res = server
        .post(&format!("{base}/proposal/accept"), alice, json!({}))
        .await;
    assert_eq!(
        (res.status, res.code()),
        (StatusCode::CONFLICT, "enable_banking_required")
    );
    // Alice gets an Enable Banking connection: the proposal offers the switch.
    let direct = server
        .store
        .get_connection(connection)
        .await
        .expect("read")
        .expect("exists");
    let enable_banking = server
        .store
        .create_connection(solde_services::NewConnection {
            household_id: direct.household_id,
            owner_user_id: direct.owner_user_id,
            connector_id: "enable-banking".to_owned(),
            sealed_credentials: "sealed-fake".to_owned(),
            sealed_session: None,
        })
        .await
        .expect("enable banking connection");
    assert_eq!(
        server.get(&base, alice).await.body["proposal"]["offer"],
        "switch"
    );
    let res = server
        .put(
            &format!("/api/v1/connections/{}/source", enable_banking.id),
            alice,
            json!({"source": "direct"}),
        )
        .await;
    assert_eq!(
        (res.status, res.code()),
        (StatusCode::CONFLICT, "not_a_direct_connection")
    );
    let res = server
        .post(&format!("{base}/proposal/dismiss"), alice, json!({}))
        .await;
    assert_eq!(res.status, StatusCode::NO_CONTENT);
    assert_eq!(server.get(&base, alice).await.body["proposal"], Value::Null);
    // A new breakage shows it again; accepting switches the bank.
    server
        .store
        .set_direct_broken_since(connection, Some(Utc::now()))
        .await
        .expect("broken again");
    let res = server
        .post(&format!("{base}/proposal/accept"), alice, json!({}))
        .await;
    assert_eq!(res.status, StatusCode::OK, "{:?}", res.body);
    assert_eq!(res.body["source"], "enable_banking");
    assert_eq!(res.body["proposal"], Value::Null);
    // Enable Banking is the source now: the direct connection never syncs.
    let res = server.post(&format!("{base}/sync"), alice, json!({})).await;
    assert_eq!(
        (res.status, res.code()),
        (StatusCode::CONFLICT, "sync_conflict")
    );
    let res = server
        .put(
            &format!("{base}/source"),
            script,
            json!({"source": "direct"}),
        )
        .await;
    assert_eq!(res.status, StatusCode::OK);
    assert_eq!(res.body["source"], "direct");

    // Replacing the credential: a browser session and a matching blob.
    let res = server
        .put(
            &format!("{base}/credential"),
            script,
            json!({"credential": credential()}),
        )
        .await;
    assert_eq!(
        (res.status, res.code()),
        (StatusCode::FORBIDDEN, "session_required")
    );
    let res = server
        .put(
            &format!("{base}/credential"),
            alice,
            json!({"credential": format!("{{\"password\":\"{CANARY}\"}}")}),
        )
        .await;
    assert_eq!(
        (res.status, res.code()),
        (StatusCode::UNPROCESSABLE_ENTITY, "invalid_credential")
    );
    let res = server
        .put(
            &format!("{base}/credential"),
            alice,
            json!({"credential": credential()}),
        )
        .await;
    assert_eq!(res.status, StatusCode::NO_CONTENT);

    // No challenge waits; unknown challenges and jobs are 404.
    assert_eq!(
        server.get(&format!("{base}/challenge"), alice).await.status,
        StatusCode::NO_CONTENT
    );
    let res = server
        .post(
            &format!("/api/v1/challenges/{unknown}/answer"),
            alice,
            json!({"answer": CANARY}),
        )
        .await;
    assert_eq!(
        (res.status, res.code()),
        (StatusCode::NOT_FOUND, "not_found")
    );
    let res = server
        .post(
            &format!("/api/v1/challenges/{unknown}/answer"),
            script,
            json!({"answer": CANARY}),
        )
        .await;
    assert_eq!(
        (res.status, res.code()),
        (StatusCode::FORBIDDEN, "session_required")
    );
    let res = server
        .post(
            &format!("/api/v1/challenges/{unknown}/answer"),
            alice,
            json!({"answer": 424242}),
        )
        .await;
    assert_eq!(
        (res.status, res.code()),
        (StatusCode::UNPROCESSABLE_ENTITY, "invalid_body")
    );
    let res = server
        .get(&format!("/api/v1/sync-jobs/{unknown}"), alice)
        .await;
    assert_eq!(
        (res.status, res.code()),
        (StatusCode::NOT_FOUND, "not_found")
    );

    // Deleting: the owner only.
    let res = server.send(Method::DELETE, &base, alice, None).await;
    assert_eq!(res.status, StatusCode::NO_CONTENT);
    assert_eq!(server.get(&base, alice).await.status, StatusCode::NOT_FOUND);

    server.finish(&[]).await;
}

/// The owner syncs by hand: the 2FA challenge reaches the web over SSE in
/// under two seconds, the answer goes through, and the job's state changes
/// arrive as events. Another member's stream stays silent and they can
/// neither read nor answer the challenge.
async fn interactive_sync_raises_a_challenge_over_sse(db: Db) {
    let Some(server) = TestServer::open(db, FIVE_MINUTES).await else {
        return;
    };
    let (alice_cookie, bob_cookie) = server.household().await;
    let (alice, bob) = (As::Cookie(&alice_cookie), As::Cookie(&bob_cookie));
    let id = server.connect_fake_bank(&alice_cookie).await;
    let base = format!("/api/v1/connections/{id}");
    let mut alice_events = server.events(alice).await;
    let mut bob_events = server.events(bob).await;

    // Bob cannot sync Alice's bank.
    let res = server.post(&format!("{base}/sync"), bob, json!({})).await;
    assert_eq!(res.status, StatusCode::NOT_FOUND);

    let started = Instant::now();
    let job = server.post(&format!("{base}/sync"), alice, json!({})).await;
    assert_eq!(job.status, StatusCode::ACCEPTED, "{:?}", job.body);
    assert_eq!(job.body["status"], "queued");
    assert_eq!(job.body["trigger"], "user_interactive");
    let job_id = job.body["id"].as_str().expect("job id").to_owned();
    let (queued, _) = alice_events.until("job", Duration::from_secs(2)).await;
    assert_eq!(queued["job_id"], job_id.as_str());
    assert_eq!(queued["status"], "queued");

    let runner = server.run_jobs();
    let (raised, before) = alice_events
        .until("challenge_raised", Duration::from_secs(2))
        .await;
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "the 2FA challenge must reach the web in under 2 s"
    );
    assert!(
        before
            .iter()
            .any(|(name, data)| name == "job" && data["status"] == "running"),
        "{before:?}"
    );
    assert_eq!(raised["connection_id"], id.as_str());
    assert_eq!(raised["challenge"]["kind"], "one_time_code");
    let challenge_id = raised["challenge"]["id"].as_str().expect("id").to_owned();

    // The polling fallback shows the same challenge, to its owner only.
    let polled = server.get(&format!("{base}/challenge"), alice).await;
    assert_eq!(polled.status, StatusCode::OK);
    assert_eq!(polled.body["id"], challenge_id.as_str());
    assert_eq!(
        server.get(&base, alice).await.body["challenge"]["id"],
        challenge_id.as_str()
    );
    assert_eq!(
        server.get(&format!("{base}/challenge"), bob).await.status,
        StatusCode::NOT_FOUND
    );
    let res = server
        .post(
            &format!("/api/v1/challenges/{challenge_id}/answer"),
            bob,
            json!({"answer": "000000"}),
        )
        .await;
    assert_eq!(
        (res.status, res.code()),
        (StatusCode::NOT_FOUND, "not_found")
    );
    let res = server
        .get(&format!("/api/v1/sync-jobs/{job_id}"), bob)
        .await;
    assert_eq!(res.status, StatusCode::NOT_FOUND);

    // Alice answers (the demo bank takes any code); the canary rides along.
    let res = server
        .post(
            &format!("/api/v1/challenges/{challenge_id}/answer"),
            alice,
            json!({"answer": format!("1234-{CANARY}")}),
        )
        .await;
    assert_eq!(res.status, StatusCode::NO_CONTENT, "{:?}", res.body);
    let (answered, _) = alice_events
        .until("challenge_answered", Duration::from_secs(5))
        .await;
    assert_eq!(answered["challenge_id"], challenge_id.as_str());
    let (done, _) = alice_events.until("job", Duration::from_secs(10)).await;
    assert_eq!(done["job_id"], job_id.as_str());
    assert_eq!(done["status"], "succeeded");
    runner.await.expect("runner");

    // The same answer again: the challenge is gone.
    let res = server
        .post(
            &format!("/api/v1/challenges/{challenge_id}/answer"),
            alice,
            json!({"answer": "1"}),
        )
        .await;
    assert_eq!(res.status, StatusCode::NOT_FOUND);
    let finished = server
        .get(&format!("/api/v1/sync-jobs/{job_id}"), alice)
        .await;
    assert_eq!(finished.body["status"], "succeeded");
    assert!(finished.body["finished_at"].is_string());
    let view = server.get(&base, alice).await;
    assert_eq!(view.body["active_job"], Value::Null);
    assert_eq!(view.body["latest_job"]["status"], "succeeded");
    assert_eq!(view.body["challenge"], Value::Null);

    // The synced accounts are Alice's private accounts.
    let accounts = server.get("/api/v1/accounts", alice).await;
    assert_eq!(accounts.body.as_array().expect("list").len(), 3);
    assert_eq!(server.get("/api/v1/accounts", bob).await.body, json!([]));

    // A sync through an API token runs unattended: it reuses the saved
    // session and never raises a challenge.
    let token = server
        .post("/api/v1/tokens", alice, json!({"name": "Script"}))
        .await
        .body["secret"]
        .as_str()
        .expect("secret")
        .to_owned();
    let job = server
        .post(&format!("{base}/sync"), As::Bearer(&token), json!({}))
        .await;
    assert_eq!(job.status, StatusCode::ACCEPTED);
    assert_eq!(job.body["trigger"], "mcp");
    server.run_jobs().await.expect("runner");
    let job = server
        .get(
            &format!("/api/v1/sync-jobs/{}", job.body["id"].as_str().expect("id")),
            alice,
        )
        .await;
    assert_ne!(job.body["status"], "queued");
    while let Some((name, _)) = alice_events.next(Duration::from_millis(200)).await {
        assert_ne!(
            name, "challenge_raised",
            "an unattended sync never asks for 2FA"
        );
    }

    // Bob heard nothing about Alice's bank.
    assert_eq!(bob_events.next(Duration::from_millis(200)).await, None);

    server.finish(&[&alice_events, &bob_events]).await;
}

/// Nobody answers: after the challenge timeout (five minutes in production,
/// shortened here) the challenge expires and the job waits for its owner.
async fn an_unanswered_challenge_needs_user_action(db: Db) {
    let Some(server) = TestServer::open(db, Duration::from_millis(300)).await else {
        return;
    };
    let (alice_cookie, _) = server.household().await;
    let alice = As::Cookie(&alice_cookie);
    let id = server.connect_fake_bank(&alice_cookie).await;
    let base = format!("/api/v1/connections/{id}");
    let mut events = server.events(alice).await;

    let job = server.post(&format!("{base}/sync"), alice, json!({})).await;
    assert_eq!(job.status, StatusCode::ACCEPTED);
    let job_id = job.body["id"].as_str().expect("id").to_owned();
    let runner = server.run_jobs();
    let (raised, _) = events
        .until("challenge_raised", Duration::from_secs(2))
        .await;
    let challenge_id = raised["challenge"]["id"].as_str().expect("id").to_owned();

    let (expired, _) = events
        .until("challenge_expired", Duration::from_secs(5))
        .await;
    assert_eq!(expired["challenge_id"], challenge_id.as_str());
    let (waiting, _) = events.until("job", Duration::from_secs(5)).await;
    assert_eq!(waiting["status"], "needs_user_action");
    let (action, _) = events
        .until("needs_user_action", Duration::from_secs(5))
        .await;
    assert_eq!(action["job_id"], job_id.as_str());
    assert_eq!(action["reason"], "challenge_expired");
    runner.await.expect("runner");

    let view = server.get(&base, alice).await;
    assert_eq!(view.body["needs_user_action"], true);
    assert_eq!(view.body["active_job"]["status"], "needs_user_action");
    assert_eq!(view.body["challenge"], Value::Null);
    assert_eq!(
        server.get(&format!("{base}/challenge"), alice).await.status,
        StatusCode::NO_CONTENT
    );
    let res = server
        .post(
            &format!("/api/v1/challenges/{challenge_id}/answer"),
            alice,
            json!({"answer": "1"}),
        )
        .await;
    assert_eq!(
        res.status,
        StatusCode::NOT_FOUND,
        "an expired challenge takes no answer"
    );

    // Syncing by hand again resumes the same job.
    let again = server.post(&format!("{base}/sync"), alice, json!({})).await;
    assert_eq!(again.status, StatusCode::ACCEPTED);
    assert_eq!(again.body["id"], job_id.as_str());
    assert_eq!(again.body["status"], "queued");

    server.finish(&[&events]).await;
}

/// Without the sync engine, the connection routes say so.
#[tokio::test]
async fn without_the_engine_connection_routes_are_unavailable() {
    let store = solde_services::connect("sqlite::memory:")
        .await
        .expect("in-memory store");
    let code = SetupCode::generate().expect("random");
    let setup_code = code.expose().to_owned();
    let router = solde_server::app(
        store,
        ApiConfig {
            setup_code: Some(code),
            ..ApiConfig::default()
        },
        solde_server::WebAssets::placeholder(),
        None,
    )
    .expect("app");
    let mut request = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/setup")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({
                "setup_code": setup_code,
                "household_name": "Test home",
                "name": "Alice Test",
                "email": "alice@example.test",
                "password": ALICE_PASSWORD.as_str(),
            })
            .to_string(),
        ))
        .expect("request");
    request
        .extensions_mut()
        .insert(ConnectInfo(std::net::SocketAddr::from((
            [192, 0, 2, 10],
            40000,
        ))));
    let response = router.clone().oneshot(request).await.expect("setup");
    let alice = cookie(&response);
    for path in [
        "/api/v1/connectors",
        "/api/v1/connections",
        "/api/v1/events",
    ] {
        let response = router
            .clone()
            .oneshot(
                Request::builder()
                    .uri(path)
                    .header(header::COOKIE, &alice)
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE, "{path}");
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes();
        let body: Value = serde_json::from_slice(&bytes).expect("JSON");
        assert_eq!(body["code"], "sync_unavailable");
    }
}
