// SPDX-License-Identifier: AGPL-3.0-or-later
//! Banque Populaire against its replayed fixtures (entirely fictional), with
//! the SDK testkit: the checks every connector needs
//! (`docs/connectors/writing-a-connector.md` § 7). The unattended re-login
//! of ADR-0005 is tested in `src/relogin_tests.rs`, where the activation
//! switch can be turned on.

use std::path::PathBuf;

use solde_connector_banque_populaire::{BanquePopulaire, KeypadDigits, manifest};
use solde_connector_sdk::crypto;
use solde_connector_sdk::http::{HttpClient, Method};
use solde_connector_sdk::testkit::{
    CANARY, Scripted, ScriptedInteraction, SyncRun, assert_ids_stable, assert_no_canary,
    assert_pending_became_booked, assert_sends_nothing, assert_session_has_no_credentials,
    assert_twins_preserved, assert_unique_ids, block_on, canary_credentials, capture_logs,
    full_sync, interactive, live_credentials, live_env, login_unattended, replay_env_ignoring,
};
use solde_connector_sdk::{
    AccountKind, BankConnector, Challenge, ConnectorError, CredentialSet, NaiveDate,
    RemoteAccountId, SessionBlob, TransactionStatus, Tz,
};

/// Random values the login puts in the authenticated authorize URL.
const RANDOM_QUERY: &[&str] = &[
    "response_type",
    "id_token_hint",
    "code_challenge",
    "code_challenge_method",
    "client_id",
    "redirect_uri",
    "scope",
    "state",
    "nonce",
    "claims",
];

fn date(y: i32, m: u32, d: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(y, m, d).expect("valid date")
}

fn day1() -> NaiveDate {
    date(2026, 1, 15)
}

fn since() -> NaiveDate {
    date(2025, 12, 1)
}

/// The fixtures' keypad: the image `fake-key-N` shows the digit N.
fn keypad() -> KeypadDigits {
    KeypadDigits::from_pairs((0..10).map(|n| {
        let image = format!("fake-key-{n}");
        (crypto::hex(&crypto::sha256(image.as_bytes())), n)
    }))
}

fn replayed(scenarios: &[&str], today: NaiveDate) -> (BanquePopulaire, HttpClient) {
    let dirs: Vec<PathBuf> = scenarios
        .iter()
        .map(|s| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("fixtures")
                .join(s)
        })
        .collect();
    let (env, http) = replay_env_ignoring(&dirs, RANDOM_QUERY, today);
    let bank = BanquePopulaire::new(env)
        .expect("connector")
        .with_keypad(keypad());
    (bank, http)
}

const PASSWORD: &str = "13572468";

fn creds() -> CredentialSet {
    CredentialSet::new()
        .with("identifier", "jane.doe.fake")
        .with("password", PASSWORD)
        .with("region", "99999")
}

/// Midnight UTC of `day`: what the fixed test clock reads.
fn at(day: NaiveDate) -> i64 {
    day.and_hms_opt(0, 0, 0)
        .expect("midnight")
        .and_utc()
        .timestamp()
}

/// A saved session, last used `idle_s` seconds before `now`, holding the
/// device the bank trusts.
fn session(now: i64, idle_s: i64, token: Option<(&str, i64)>) -> SessionBlob {
    let token = token.map_or("null".to_owned(), |(value, expires_at)| {
        format!(r#"{{"value":"{value}","expires_at":{expires_at}}}"#)
    });
    SessionBlob::new(
        format!(
            r#"{{"v":1,"key":"session-key-fake","region":"99999",
            "term_id":"00000000-0000-4000-8000-000000000001",
            "logged_in_at":{logged},"last_activity":{last},
            "jar":{{"cookies":[{{"name":"iam","value":"session-{CANARY}",
              "domain":"99999-auth-iag.banquepopulaire.fr","host_only":true,"path":"/","expires":null}}]}},
            "token":{token}}}"#,
            logged = now - idle_s - 60,
            last = now - idle_s,
        )
        .into_bytes(),
    )
}

fn interactive_sync(scenarios: &[&str], today: NaiveDate) -> SyncRun {
    let (bank, _) = replayed(scenarios, today);
    let io = ScriptedInteraction::new(vec![Scripted::Validated]);
    let ctx = interactive(&io, creds());
    let run = block_on(full_sync(&bank, &ctx, None, since())).expect("sync succeeds");
    assert_eq!(
        io.challenges(),
        [Challenge::AppValidation {
            label: "Approve the sign-in in the Banque Populaire app (Sécur'Pass)".to_owned()
        }]
    );
    // The first authenticate call and the password submit: both marked.
    assert_eq!(ctx.sca_requests_sent(), 2);
    run
}

/// The error of a call expected to fail (`LoginOutcome` and `SyncRun` hold
/// sessions, so they have no `Debug` for `expect_err`).
fn failure<T>(result: Result<T, ConnectorError>) -> ConnectorError {
    match result {
        Ok(_) => panic!("expected an error"),
        Err(err) => err,
    }
}

fn chk() -> RemoteAccountId {
    RemoteAccountId::new("pfm-chk-0001")
}

#[test]
fn manifest_is_experimental_and_does_not_declare_relogin_yet() {
    let m = manifest();
    assert_eq!(m.id, "banque-populaire");
    assert_eq!(m.stability, solde_connector_sdk::Stability::Experimental);
    assert!(m.capabilities.accounts && m.capabilities.transactions);
    assert!(!m.capabilities.positions);
    assert!(
        !m.capabilities.unattended_relogin,
        "declared only once ADR-0005 § 5 is proven for this bank"
    );
    let names: Vec<_> = m.credential_fields.iter().map(|f| f.name).collect();
    assert_eq!(names, ["identifier", "password", "region"]);
    assert!(m.credential_fields[1].kind.is_secret());
}

#[test]
fn full_sync_on_a_new_device_with_securpass() {
    let run = interactive_sync(&["day1"], day1());

    let summary: Vec<_> = run
        .accounts
        .iter()
        .map(|a| {
            (
                a.remote_id.as_str(),
                a.kind,
                a.name.as_str(),
                a.balance_minor,
            )
        })
        .collect();
    assert_eq!(
        summary,
        [
            (
                "pfm-chk-0001",
                AccountKind::Checking,
                "Current account",
                Some(152_347)
            ),
            (
                "pfm-sav-0001",
                AccountKind::Savings,
                "Livret A",
                Some(420_010)
            ),
            (
                "pfm-sav-0002",
                AccountKind::Savings,
                "Livret Jeune",
                Some(15_000)
            ),
            (
                "contract:ctr-crd-0001",
                AccountKind::Loan,
                "Revolving credit",
                None
            ),
        ],
        "cards and unknown families (a retirement plan) are not accounts"
    );
    assert_eq!(
        run.accounts[0].iban.as_deref(),
        Some("FR7600000000000000000000000")
    );

    let checking = &run.transactions[&chk()];
    // 55 booked rows, one older than `since`, plus one pending.
    assert_eq!(checking.len(), 55);
    let pending: Vec<_> = checking
        .iter()
        .filter(|t| t.status == TransactionStatus::Pending)
        .collect();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].amount_minor, -1840);
    assert!(checking.iter().all(|t| t.booking_date >= since()));
    let salary = checking
        .iter()
        .find(|t| t.remote_id.as_deref() == Some("tx-chk-0000"))
        .expect("salary");
    assert_eq!(
        (salary.amount_minor, salary.label.as_str()),
        (215_000, "SALARY ACME CORP")
    );
    assert!(
        checking.iter().any(|t| t
            .remote_id
            .as_deref()
            .is_some_and(|id| id.starts_with("syn2:"))),
        "a row without a bank id gets a synthetic one"
    );
    assert_unique_ids(checking);
    assert_twins_preserved(checking, 1);

    let savings = &run.transactions[&RemoteAccountId::new("pfm-sav-0001")];
    let amounts: Vec<_> = savings.iter().map(|t| t.amount_minor).collect();
    assert_eq!(amounts, [10_000, 3_782]);
    assert!(run.transactions[&RemoteAccountId::new("pfm-sav-0002")].is_empty());
    assert!(run.transactions[&RemoteAccountId::new("contract:ctr-crd-0001")].is_empty());
}

#[test]
fn paging_stops_at_the_requested_day_and_moves_forward() {
    let (bank, http) = replayed(&["day1"], day1());
    let io = ScriptedInteraction::new(vec![Scripted::Validated]);
    block_on(full_sync(&bank, &interactive(&io, creds()), None, since())).expect("sync");
    let pfm: Vec<_> = http
        .requests()
        .into_iter()
        .filter(|r| r.path.ends_with("/transactions"))
        .collect();
    // Current account: pending, page 1, page 2. Each savings: pending, page 1.
    assert_eq!(pfm.len(), 7);
    assert!(pfm.iter().all(|r| r.method == Method::Get));
}

#[test]
fn a_trusted_device_needs_the_password_only() {
    let (bank, http) = replayed(&["day1", "trusted"], day1());
    let io = ScriptedInteraction::new(vec![]);
    let ctx = interactive(&io, creds());
    let outcome = block_on(bank.login(&ctx, None)).expect("login");
    assert!(io.challenges().is_empty(), "no Sécur'Pass");
    assert_eq!(ctx.sca_requests_sent(), 2);
    assert_eq!(
        outcome.valid_until, None,
        "a minutes-long session is no consent"
    );
    assert!(
        http.requests()
            .iter()
            .any(|r| r.method == Method::Put && r.path == "/bapi/user/v1/user/lastConnect"),
        "the device is presented after the login"
    );
}

#[test]
fn ids_stay_stable_across_runs() {
    let a = interactive_sync(&["day1"], day1());
    let b = interactive_sync(&["day1"], day1());
    assert_ids_stable(&a.all_transactions(), &b.all_transactions());
}

#[test]
fn a_pending_payment_becomes_booked() {
    let before = interactive_sync(&["day1"], day1());
    let after = interactive_sync(&["day1", "day2"], date(2026, 1, 16));
    assert_pending_became_booked(&before.transactions[&chk()], &after.transactions[&chk()]);
}

#[test]
fn the_session_reuses_the_device_and_holds_no_credentials() {
    let (bank, _) = replayed(&["day1"], day1());
    let canary = canary_credentials(&manifest())
        .with("password", PASSWORD)
        .with("region", "99999");
    let io = ScriptedInteraction::new(vec![Scripted::Validated]);
    let outcome = block_on(bank.login(&interactive(&io, canary), None)).expect("login");
    assert_session_has_no_credentials(&outcome.session, &manifest());
    let text = String::from_utf8_lossy(outcome.session.expose()).into_owned();
    assert!(!text.contains(PASSWORD), "the password");
    assert!(!text.contains("key-id-"), "a keypad key id");
    assert!(text.contains("term_id"), "the device the bank will trust");
}

#[test]
fn no_secret_in_logs_or_errors() {
    let ((), logs) = capture_logs(|| {
        let (bank, _) = replayed(&["day1"], day1());
        let canary = canary_credentials(&manifest())
            .with("password", PASSWORD)
            .with("region", "99999");
        let io = ScriptedInteraction::new(vec![Scripted::Validated]);
        let run = block_on(full_sync(&bank, &interactive(&io, canary), None, since()));
        assert!(run.is_ok());
        // A failing login must not leak either.
        let (bank, _) = replayed(&["day1", "wrong-password"], day1());
        let io = ScriptedInteraction::new(vec![]);
        let canary = canary_credentials(&manifest())
            .with("password", PASSWORD)
            .with("region", "99999");
        let err = failure(block_on(bank.login(&interactive(&io, canary), None)));
        assert_no_canary(&err.to_string(), "error");
    });
    assert_no_canary(&logs, "logs");
    assert!(!logs.contains(PASSWORD));
    assert!(!logs.contains("key-id-"));
}

#[test]
fn unattended_without_a_session_sends_nothing() {
    let (bank, http) = replayed(&["day1"], day1());
    let report = block_on(login_unattended(&bank, &http, None));
    assert!(matches!(report.result, Err(ConnectorError::ScaRequired)));
    assert_sends_nothing(&report);
}

#[test]
fn unattended_with_a_dead_session_sends_nothing() {
    let (bank, http) = replayed(&["day1"], day1());
    // Idle for 11 minutes: the bank ended it at 10.
    let report = block_on(login_unattended(
        &bank,
        &http,
        Some(session(at(day1()), 11 * 60, None)),
    ));
    assert!(matches!(report.result, Err(ConnectorError::SessionExpired)));
    assert_sends_nothing(&report);
}

#[test]
fn unattended_mints_a_token_from_a_live_session() {
    let (bank, http) = replayed(&["day1", "sso"], day1());
    let prev = session(at(day1()), 3 * 60, None);
    let report = block_on(login_unattended(&bank, &http, Some(prev)));
    let session = report.result.expect("silent login").session;
    assert!(
        report
            .requests
            .iter()
            .all(|r| !r.path.contains("identificationRouting")),
        "no identifier is sent"
    );
    let accounts = block_on(bank.accounts(&session)).expect("accounts");
    assert_eq!(accounts.len(), 4);
}

#[test]
fn unattended_stops_when_the_bank_wants_a_login_again() {
    let (bank, http) = replayed(&["day1", "sso", "sso-refused"], day1());
    let report = block_on(login_unattended(
        &bank,
        &http,
        Some(session(at(day1()), 60, None)),
    ));
    assert!(matches!(report.result, Err(ConnectorError::SessionExpired)));
}

#[test]
fn an_interactive_login_on_a_live_session_asks_nothing() {
    let (bank, _) = replayed(&["day1", "sso"], day1());
    let io = ScriptedInteraction::new(vec![]);
    let ctx = interactive(&io, creds());
    block_on(bank.login(&ctx, Some(session(at(day1()), 60, None)))).expect("login");
    assert_eq!(ctx.sca_requests_sent(), 0);
    assert!(io.challenges().is_empty());
}

#[test]
fn an_expired_token_is_minted_again_once() {
    let (bank, http) = replayed(&["day1", "sso", "token-expired"], day1());
    let now = at(day1());
    // A fresh connector (no state in memory), a token the bank refuses.
    let blob = session(now, 60, Some((&format!("old-{CANARY}"), now + 200)));
    let accounts = block_on(bank.accounts(&blob)).expect("accounts");
    assert_eq!(accounts.len(), 4);
    let synthesis = http
        .requests()
        .iter()
        .filter(|r| r.path.ends_with("augmentedSynthesisViews"))
        .count();
    assert_eq!(synthesis, 2);
}

#[test]
fn data_calls_on_a_dead_session_fail_without_requests() {
    let (bank, http) = replayed(&["day1"], day1());
    let err = block_on(bank.accounts(&session(at(day1()), 20 * 60, None))).expect_err("expired");
    assert_eq!(err, ConnectorError::SessionExpired);
    assert_eq!(http.request_count(), 0);
    let err =
        block_on(bank.accounts(&SessionBlob::new(b"not ours".to_vec()))).expect_err("unreadable");
    assert_eq!(err, ConnectorError::SessionExpired);
}

#[test]
fn a_wrong_password_stops_at_once() {
    let (bank, http) = replayed(&["day1", "wrong-password"], day1());
    let io = ScriptedInteraction::new(vec![]);
    let ctx = interactive(&io, creds());
    let err = failure(block_on(bank.login(&ctx, None)));
    assert_eq!(err, ConnectorError::AuthFailed);
    let submits = http
        .requests()
        .iter()
        .filter(|r| r.path == "/am/json/authenticate")
        .count();
    assert_eq!(submits, 2, "the start and ONE password submit");
}

#[test]
fn a_password_the_keypad_cannot_type_is_never_sent() {
    let (bank, http) = replayed(&["day1"], day1());
    let io = ScriptedInteraction::new(vec![]);
    let ctx = interactive(&io, creds().with("password", "not-digits"));
    let err = failure(block_on(bank.login(&ctx, None)));
    assert_eq!(err, ConnectorError::AuthFailed);
    assert_eq!(ctx.sca_requests_sent(), 1, "the start only");
    assert!(
        http.requests()
            .iter()
            .filter(|r| r.path == "/am/json/authenticate")
            .count()
            == 1
    );
}

#[test]
fn an_unknown_keypad_stops_before_the_password() {
    let dirs = [PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/day1")];
    let (env, _) = replay_env_ignoring(&dirs, RANDOM_QUERY, day1());
    // The compiled table: empty until S2 § 7 fact 2 is measured.
    let bank = BanquePopulaire::new(env).expect("connector");
    let io = ScriptedInteraction::new(vec![]);
    let ctx = interactive(&io, creds());
    let err = failure(block_on(bank.login(&ctx, None)));
    assert!(matches!(err, ConnectorError::Broken { .. }), "{err}");
    assert_eq!(ctx.sca_requests_sent(), 1, "no password submit");
}

#[test]
fn a_refused_securpass_is_a_cancelled_challenge() {
    let (bank, _) = replayed(&["day1", "securpass-refused"], day1());
    let io = ScriptedInteraction::new(vec![Scripted::Validated]);
    let err = failure(block_on(bank.login(&interactive(&io, creds()), None)));
    assert_eq!(err, ConnectorError::ChallengeCancelled);
}

#[test]
fn a_dismissed_securpass_stops_before_polling() {
    let (bank, http) = replayed(&["day1"], day1());
    let io = ScriptedInteraction::new(vec![Scripted::Fail(
        solde_connector_sdk::InteractionError::Cancelled,
    )]);
    let err = failure(block_on(bank.login(&interactive(&io, creds()), None)));
    assert_eq!(err, ConnectorError::ChallengeCancelled);
    let calls = http
        .requests()
        .iter()
        .filter(|r| r.path == "/am/json/authenticate")
        .count();
    assert_eq!(calls, 2, "no poll after a dismissed challenge");
}

#[test]
fn another_login_stack_is_refused() {
    let (bank, _) = replayed(&["day1", "not-iag"], day1());
    let io = ScriptedInteraction::new(vec![]);
    let err = failure(block_on(bank.login(&interactive(&io, creds()), None)));
    assert!(matches!(err, ConnectorError::Broken { .. }), "{err}");
}

#[test]
fn a_region_that_is_not_a_bank_code_is_refused_before_any_request() {
    let (bank, http) = replayed(&["day1"], day1());
    let io = ScriptedInteraction::new(vec![]);
    let ctx = interactive(&io, creds().with("region", "evil.example.org/x"));
    assert!(block_on(bank.login(&ctx, None)).is_err());
    assert_eq!(http.request_count(), 0);
}

#[test]
fn an_unknown_currency_is_a_broken_connector() {
    let (bank, _) = replayed(&["day1", "bad-currency"], day1());
    let io = ScriptedInteraction::new(vec![Scripted::Validated]);
    let err = failure(block_on(full_sync(
        &bank,
        &interactive(&io, creds()),
        None,
        since(),
    )));
    assert!(matches!(err, ConnectorError::Broken { .. }), "{err}");
}

#[test]
fn an_empty_page_ends_the_listing() {
    let (bank, _) = replayed(&["day1", "empty-page"], day1());
    let io = ScriptedInteraction::new(vec![Scripted::Validated]);
    let session = block_on(bank.login(&interactive(&io, creds()), None))
        .expect("login")
        .session;
    block_on(bank.accounts(&session)).expect("accounts");
    let rows = block_on(bank.transactions(&session, &chk(), since())).expect("rows");
    // 50 booked rows and the pending one.
    assert_eq!(rows.len(), 51);
}

/// Against your own account, on your machine only:
/// `SOLDE_LIVE_IDENTIFIER=... SOLDE_LIVE_PASSWORD=... SOLDE_LIVE_REGION=... \
///  cargo test -p solde-connector-banque-populaire -- --ignored live`.
/// It needs the keypad table of S2 § 7 fact 2 in `keypad::KNOWN_KEYS`, and
/// may push a Sécur'Pass to your phone. It prints counts only.
#[test]
#[ignore = "needs a real account; never in CI"]
fn live() {
    let Some(creds) = live_credentials(&manifest(), "SOLDE_LIVE") else {
        panic!("set SOLDE_LIVE_IDENTIFIER, SOLDE_LIVE_PASSWORD and SOLDE_LIVE_REGION");
    };
    let bank = BanquePopulaire::new(live_env(Tz::Europe__Paris)).expect("connector");
    let io = ScriptedInteraction::new(vec![Scripted::Validated]);
    let run =
        block_on(full_sync(&bank, &interactive(&io, creds), None, since())).expect("live sync");
    // Nothing derived from the live data is printed: a pass or a failure
    // message is all the run shows.
    assert!(
        !run.accounts.is_empty(),
        "the live sync returned no account"
    );
}
