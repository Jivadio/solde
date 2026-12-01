//! The spike against a fake bank on loopback and a shell-script login driver.
//! No real network, no real data: every value below is made up.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Form, Json, Router};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use solde_connector_sdk::SecretString;
use solde_connector_sdk::http::Url;
use solde_spike_s2_banque_populaire::driver::{DriverCommand, Prompter};
use solde_spike_s2_banque_populaire::site::Site;
use solde_spike_s2_banque_populaire::{Options, run};

const SID: &str = "fake-session-cookie-value";
const IDENTIFIER: &str = "x1234567";
const ACCESS: &str = "fake-access-token-value";

#[derive(Default)]
struct Bank {
    challenges: Mutex<HashMap<String, String>>,
    session_valid: AtomicBool,
    redirect_authn: AtomicBool,
    evil_action: AtomicBool,
    transaction_calls: AtomicUsize,
    evil_hits: AtomicUsize,
    port: AtomicUsize,
}

type Shared = Arc<Bank>;

fn has_session(headers: &HeaderMap, bank: &Bank) -> bool {
    bank.session_valid.load(Ordering::SeqCst)
        && headers
            .get(header::COOKIE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|c| c.contains(&format!("sid={SID}")))
}

async fn authorize(
    State(bank): State<Shared>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    assert_eq!(q.get("client_id").map(String::as_str), Some("fake-client"));
    assert_eq!(
        q.get("code_challenge_method").map(String::as_str),
        Some("S256")
    );
    assert!(q.contains_key("nonce"));
    bank.challenges
        .lock()
        .expect("lock")
        .insert("current".into(), q["code_challenge"].clone());
    let action = if bank.evil_action.load(Ordering::SeqCst) {
        format!("http://localhost:{}/evil", bank.port.load(Ordering::SeqCst))
    } else {
        "/dacsrest/api/v1u0/authn".to_owned()
    };
    Json(json!({"action": action, "parameters": {"SAMLRequest": "fake-saml-request"}}))
        .into_response()
}

async fn authn(
    State(bank): State<Shared>,
    headers: HeaderMap,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    assert_eq!(
        form.get("SAMLRequest").map(String::as_str),
        Some("fake-saml-request")
    );
    if !has_session(&headers, &bank) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if bank.redirect_authn.load(Ordering::SeqCst) {
        return (
            StatusCode::SEE_OTHER,
            [(header::LOCATION, "/dacsrest/api/v1u0/transaction/ctx")],
        )
            .into_response();
    }
    authn_body().into_response()
}

fn authn_body() -> Json<Value> {
    Json(json!({"response": {"status": "AUTHENTICATION_SUCCESS",
        "saml2_post": {"action": "/consume", "samlResponse": "fake-saml-response"}}}))
}

async fn authn_transaction(State(bank): State<Shared>, headers: HeaderMap) -> Response {
    if !has_session(&headers, &bank) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    authn_body().into_response()
}

async fn consume(Form(form): Form<HashMap<String, String>>) -> Response {
    assert_eq!(
        form.get("SAMLResponse").map(String::as_str),
        Some("fake-saml-response")
    );
    Json(json!({"parameters": {"code": "fake-auth-code"}})).into_response()
}

async fn token(State(bank): State<Shared>, Form(form): Form<HashMap<String, String>>) -> Response {
    assert_eq!(form["grant_type"], "authorization_code");
    assert_eq!(form["code"], "fake-auth-code");
    assert_eq!(form["redirect_uri"], "https://app.invalid/cb");
    let challenge = bank.challenges.lock().expect("lock")["current"].clone();
    let computed = URL_SAFE_NO_PAD.encode(Sha256::digest(form["code_verifier"].as_bytes()));
    assert_eq!(
        computed, challenge,
        "PKCE verifier must match the challenge"
    );
    Json(json!({"access_token": ACCESS, "token_type": "Bearer", "expires_in": 267})).into_response()
}

fn bearer_ok(headers: &HeaderMap) -> bool {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        == Some(&format!("Bearer {ACCESS}"))
}

async fn synthesis(headers: HeaderMap) -> Response {
    if !bearer_ok(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    Json(json!({"items": [
        {"identification": {"productFamilyPFM": {"code": "1"}, "contractPfmId": 1001,
            "contractId": {"id": "FAKE-IBAN-0001"}}, "label": "Fake Jane Doe current"},
        {"identification": {"productFamilyPFM": {"code": "3"}, "subProductFamilyPFM": {"code": "01"},
            "contractPfmId": 1002}},
        {"identification": {"productFamilyPFM": {"code": "4"}, "subProductFamilyPFM": {"code": "10"},
            "contractPfmId": null}},
    ]}))
    .into_response()
}

async fn transactions(
    State(bank): State<Shared>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    if !bearer_ok(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    bank.transaction_calls.fetch_add(1, Ordering::SeqCst);
    let rows = |dates: &[&str]| -> Vec<Value> {
        dates
            .iter()
            .enumerate()
            .map(|(i, d)| {
                json!({"id": format!("tx-{i}"), "accountId": q["accountIds"], "amount": "-12.50",
                    "label": "FAKE COFFEE SHOP", "parsedData": {"accountingDate": d}})
            })
            .collect()
    };
    match (
        q["accountIds"].as_str(),
        q.get("pageToken").map(String::as_str),
    ) {
        ("1001", None) => Json(json!({"data": rows(&["2026-11-20", "2026-11-10"]),
            "meta": {"nextPageToken": "p2"}})),
        // second page reaches past the 90-day window: the walk must stop here
        ("1001", Some("p2")) => Json(json!({"data": rows(&["2026-09-01", "2026-06-01"]),
            "meta": {"nextPageToken": "p3"}})),
        ("1002", None) => Json(json!({"data": rows(&["2026-11-25"]), "meta": {}})),
        _ => Json(json!({"data": [], "meta": {}})),
    }
    .into_response()
}

async fn evil(State(bank): State<Shared>) -> StatusCode {
    bank.evil_hits.fetch_add(1, Ordering::SeqCst);
    StatusCode::OK
}

async fn start_bank(bank: Shared) -> Url {
    let app = Router::new()
        .route("/api/oauth/v2/authorize", post(authorize))
        .route("/dacsrest/api/v1u0/authn", post(authn))
        .route("/dacsrest/api/v1u0/transaction/ctx", get(authn_transaction))
        .route("/consume", post(consume))
        .route("/api/oauth/v2/token", post(token))
        .route("/bapi/contract/v2/augmentedSynthesisViews", get(synthesis))
        .route("/pfm/user/v1.1/transactions", get(transactions))
        .route("/evil", post(evil).get(evil))
        .with_state(bank.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    bank.port.store(usize::from(addr.port()), Ordering::SeqCst);
    tokio::spawn(async move { axum::serve(listener, app).await.expect("serve") });
    Url::parse(&format!("http://{addr}/")).expect("url")
}

/// A login driver that follows the protocol of `src/driver.rs`, as a shell script.
fn write_driver(dir: &Path, script_body: &str) -> DriverCommand {
    let path = dir.join("driver.sh");
    std::fs::write(&path, script_body).expect("write driver");
    DriverCommand {
        program: "sh".into(),
        args: vec![path.to_string_lossy().into_owned()],
    }
}

const GOOD_DRIVER: &str = r#"
read start
case "$start" in *x1234567*) ;; *) echo '{"event":"error","code":"IDENTIFIER_NOT_RECEIVED"}'; exit 1;; esac
echo '{"event":"keypad","buttons":10}'
read buttons
case "$buttons" in *'"indexes":[3,1,4,1,5,9,2]'*) ;; *) echo '{"event":"error","code":"BAD_BUTTONS"}'; exit 1;; esac
echo '{"event":"awaiting_approval"}'
echo '{"event":"state","cookies":[{"name":"sid","value":"fake-session-cookie-value","domain":".banquepopulaire.fr"}],"authorize_params":{"client_id":"fake-client","redirect_uri":"https://app.invalid/cb","response_type":"code"}}'
"#;

struct Canned {
    approvals: usize,
    indexes: Vec<usize>,
}

impl Prompter for Canned {
    fn identifier(&mut self) -> Result<SecretString, String> {
        Ok(SecretString::new(IDENTIFIER))
    }
    fn keypad_indexes(&mut self, _dir: &Path) -> Result<Vec<usize>, String> {
        Ok(self.indexes.clone())
    }
    fn approval_pending(&mut self) {
        self.approvals += 1;
    }
}

fn canned() -> Canned {
    Canned {
        approvals: 0,
        indexes: vec![3, 1, 4, 1, 5, 9, 2],
    }
}

fn options(probes: Vec<Duration>) -> Options {
    Options {
        region_code: "RIVES_DE_PARIS".into(),
        days: 90,
        today: chrono::NaiveDate::from_ymd_opt(2026, 12, 1).expect("date"),
        probes,
    }
}

fn scratch(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("s2-test-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("mkdir");
    dir
}

fn assert_scrubbed(json: &str) {
    for (index, secret) in [
        IDENTIFIER,
        SID,
        ACCESS,
        "fake-auth-code",
        "fake-saml",
        "FAKE-IBAN",
        "Jane Doe",
        "COFFEE",
        "-12.50",
        "tx-0",
        "127.0.0.1",
        "http",
        "1001",
    ]
    .iter()
    .enumerate()
    {
        assert!(
            !json.contains(secret),
            "report leaks forbidden value #{index}"
        );
    }
}

#[tokio::test]
async fn happy_path_lists_accounts_reads_window_and_probes() {
    let bank: Shared = Arc::default();
    bank.session_valid.store(true, Ordering::SeqCst);
    bank.redirect_authn.store(true, Ordering::SeqCst);
    let site = Site::local(&start_bank(bank.clone()).await);
    let command = write_driver(&scratch("happy"), GOOD_DRIVER);
    let mut prompter = canned();

    let report = run(
        &site,
        &command,
        &mut prompter,
        &options(vec![Duration::from_millis(50)]),
    )
    .await;

    assert_eq!(report.login.error_code, None);
    assert_eq!(report.login.keypad_buttons, 10);
    assert_eq!(report.login.positions_entered, 7);
    assert_eq!(report.login.cookie_count, 1);
    assert_eq!(prompter.approvals, 1);
    assert_eq!(report.synthesis.contract_count, 3);
    assert_eq!(report.synthesis.without_pfm_id, 1);
    assert_eq!(report.synthesis.families["1/-"], 1);
    assert_eq!(report.synthesis.families["3/01"], 1);
    assert_eq!(
        report.accounts.len(),
        2,
        "the contract without a PFM id has no feed"
    );
    let current = &report.accounts[0];
    assert_eq!(
        (current.pages, current.rows, current.rows_in_window),
        (2, 4, 2)
    );
    assert_eq!(current.oldest_age_days, Some(183));
    assert!(!current.truncated_at_page_cap);
    assert!(report.verdict.accounts_listed && report.verdict.transactions_read);
    assert_eq!(report.probes.len(), 1);
    assert_eq!(report.probes[0].outcome, "ok");
    assert_eq!(bank.transaction_calls.load(Ordering::SeqCst), 3);
    assert_scrubbed(&serde_json::to_string(&report).expect("json"));
}

#[tokio::test]
async fn an_expired_sso_session_is_reported_and_stops_the_probes() {
    let bank: Shared = Arc::default();
    bank.session_valid.store(true, Ordering::SeqCst);
    let site = Site::local(&start_bank(bank.clone()).await);
    let command = write_driver(&scratch("expired"), GOOD_DRIVER);
    let flip = bank.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(150)).await;
        flip.session_valid.store(false, Ordering::SeqCst);
    });
    let probes = vec![Duration::from_millis(400), Duration::from_millis(900)];

    let report = run(&site, &command, &mut canned(), &options(probes)).await;

    assert!(report.verdict.transactions_read);
    assert_eq!(report.probes.len(), 1, "no probe after the first expiry");
    assert_eq!(report.probes[0].outcome, "SESSION_EXPIRED");
    assert!(report.verdict.first_expired_probe_s.is_some());
}

#[tokio::test]
async fn a_url_outside_the_allow_list_is_never_called() {
    let bank: Shared = Arc::default();
    bank.session_valid.store(true, Ordering::SeqCst);
    bank.evil_action.store(true, Ordering::SeqCst);
    let site = Site::local(&start_bank(bank.clone()).await);
    let command = write_driver(&scratch("evil"), GOOD_DRIVER);

    let report = run(&site, &command, &mut canned(), &options(vec![])).await;

    let step = &report.steps[0];
    assert!(!step.ok);
    assert_eq!(step.code.as_deref(), Some("HOST_NOT_ALLOWED"));
    assert!(report.accounts.is_empty());
    assert_eq!(bank.evil_hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_driver_failure_becomes_a_fixed_code() {
    let bank: Shared = Arc::default();
    let site = Site::local(&start_bank(bank).await);
    let command = write_driver(
        &scratch("fail"),
        "read start\necho '{\"event\":\"error\",\"code\":\"BAD_CREDENTIALS\"}'\n",
    );
    let report = run(&site, &command, &mut canned(), &options(vec![])).await;
    assert_eq!(report.login.error_code.as_deref(), Some("BAD_CREDENTIALS"));

    let command = write_driver(
        &scratch("fail2"),
        "read start\necho '{\"event\":\"error\",\"code\":\"bad text with x1234567\"}'\n",
    );
    let report = run(&site_again(), &command, &mut canned(), &options(vec![])).await;
    assert_eq!(report.login.error_code.as_deref(), Some("DRIVER_ERROR"));
    assert_scrubbed(&serde_json::to_string(&report).expect("json"));
}

fn site_again() -> Site {
    Site::local(&Url::parse("http://127.0.0.1:9/").expect("url"))
}

#[tokio::test]
async fn a_malformed_keypad_answer_stops_before_the_driver_clicks() {
    let site = site_again();
    let command = write_driver(&scratch("short"), GOOD_DRIVER);
    let mut prompter = canned();
    prompter.indexes = vec![1, 2, 3];
    let report = run(&site, &command, &mut prompter, &options(vec![])).await;
    assert_eq!(
        report.login.error_code.as_deref(),
        Some("BAD_KEYPAD_ANSWER")
    );

    let mut prompter = canned();
    prompter.indexes = vec![1, 2, 3, 4, 5, 10];
    let report = run(&site, &command, &mut prompter, &options(vec![])).await;
    assert_eq!(
        report.login.error_code.as_deref(),
        Some("BAD_KEYPAD_ANSWER")
    );
}

#[tokio::test]
async fn an_unknown_region_is_refused_before_anything_starts() {
    let mut opts = options(vec![]);
    opts.region_code = "ATLANTIS".into();
    let command = DriverCommand {
        program: "/nonexistent".into(),
        args: vec![],
    };
    let report = run(&site_again(), &command, &mut canned(), &opts).await;
    assert_eq!(report.login.error_code.as_deref(), Some("UNKNOWN_REGION"));
}
