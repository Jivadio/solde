// SPDX-License-Identifier: AGPL-3.0-or-later
//! The unattended re-login of ADR-0005, against the replayed fixtures.
//!
//! These tests live in the crate because they turn on the activation switch
//! ([`crate::RELOGIN_ACTIVATED`] is off until S2 § 7 is proven), which no
//! code outside the crate can do.

use std::path::PathBuf;

use solde_connector_sdk::testkit::{
    CANARY, RecordingLedger, ReloginReport, assert_no_canary, block_on, capture_logs,
    login_relogin, replay_env_ignoring,
};
use solde_connector_sdk::{
    BankConnector, ConnectorError, CredentialSet, NaiveDate, SessionBlob, crypto,
};

use crate::{BanquePopulaire, KeypadDigits};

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

const TERM_ID: &str = "00000000-0000-4000-8000-000000000001";

fn today() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 1, 15).expect("date")
}

fn now() -> i64 {
    today()
        .and_hms_opt(0, 0, 0)
        .expect("midnight")
        .and_utc()
        .timestamp()
}

fn keypad() -> KeypadDigits {
    KeypadDigits::from_pairs((0..10).map(|n| {
        let image = format!("fake-key-{n}");
        (crypto::hex(&crypto::sha256(image.as_bytes())), n)
    }))
}

/// A connector replaying `scenarios`, with the activation switch on.
fn activated(scenarios: &[&str]) -> (BanquePopulaire, solde_connector_sdk::http::HttpClient) {
    let (bank, http) = replayed(scenarios);
    let mut bank = bank.with_keypad(keypad());
    bank.relogin_activated = true;
    (bank, http)
}

fn replayed(scenarios: &[&str]) -> (BanquePopulaire, solde_connector_sdk::http::HttpClient) {
    let dirs: Vec<PathBuf> = scenarios
        .iter()
        .map(|s| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("fixtures")
                .join(s)
        })
        .collect();
    let (env, http) = replay_env_ignoring(&dirs, RANDOM_QUERY, today());
    (BanquePopulaire::new(env).expect("connector"), http)
}

/// What the engine opens from the re-login secret: every field but a
/// signing key.
fn creds() -> CredentialSet {
    CredentialSet::new()
        .with("identifier", "jane.doe.fake")
        .with("password", "13572468")
        .with("region", "99999")
}

/// A saved session on the trusted device, idle for `idle_s` seconds.
fn session(idle_s: i64) -> SessionBlob {
    SessionBlob::new(
        format!(
            r#"{{"v":1,"key":"session-key-fake","region":"99999","term_id":"{TERM_ID}",
            "logged_in_at":{logged},"last_activity":{last},
            "jar":{{"cookies":[{{"name":"iam","value":"session-{CANARY}",
              "domain":"99999-auth-iag.banquepopulaire.fr","host_only":true,"path":"/","expires":null}}]}},
            "token":null}}"#,
            logged = now() - idle_s - 60,
            last = now() - idle_s,
        )
        .into_bytes(),
    )
}

/// The authenticate calls of a report: the start, then the password submit.
fn authenticate_calls(report: &ReloginReport) -> usize {
    report
        .requests
        .iter()
        .filter(|r| r.path == "/am/json/authenticate")
        .count()
}

fn relogin(scenarios: &[&str], ledger: &RecordingLedger) -> ReloginReport {
    let (bank, http) = activated(scenarios);
    block_on(login_relogin(
        &bank,
        &http,
        creds(),
        Some(session(20 * 60)),
        ledger,
    ))
}

#[test]
fn an_expired_session_on_a_trusted_device_logs_in_again_once() {
    let ledger = RecordingLedger::new();
    let (bank, http) = activated(&["day1", "trusted"]);
    let report = block_on(login_relogin(
        &bank,
        &http,
        creds(),
        Some(session(20 * 60)),
        &ledger,
    ));
    let outcome = report.result.expect("re-login");
    assert_eq!(report.password_submits, 1);
    assert!(report.accepted);
    assert_eq!((ledger.sent(), ledger.accepted()), (1, 1));
    // The same device, presented again; the data calls run on the new session.
    let text = String::from_utf8_lossy(outcome.session.expose()).into_owned();
    assert!(text.contains(TERM_ID));
    assert!(!text.contains("13572468"));
    let accounts = block_on(bank.accounts(&outcome.session)).expect("accounts");
    assert_eq!(accounts.len(), 4);
}

#[test]
fn a_second_factor_announced_stops_before_the_password() {
    let ledger = RecordingLedger::new();
    let report = relogin(&["day1", "relogin-second-factor"], &ledger);
    assert!(matches!(report.result, Err(ConnectorError::ScaRequired)));
    assert_eq!(report.password_submits, 0);
    assert_eq!(ledger.sent(), 0);
    assert_eq!(authenticate_calls(&report), 1, "the announcement only");
}

#[test]
fn a_second_factor_after_the_password_is_not_answered() {
    let ledger = RecordingLedger::new();
    let report = relogin(&["day1", "relogin-after-password"], &ledger);
    assert!(matches!(report.result, Err(ConnectorError::ScaRequired)));
    assert_eq!(report.password_submits, 1);
    assert!(!report.accepted);
    assert_eq!(authenticate_calls(&report), 2, "no poll, no answer");
}

#[test]
fn a_refused_password_is_never_retried() {
    let ledger = RecordingLedger::new();
    let report = relogin(&["day1", "relogin-refused"], &ledger);
    assert!(matches!(report.result, Err(ConnectorError::AuthFailed)));
    assert_eq!(report.password_submits, 1);
    assert!(!report.accepted);
}

#[test]
fn an_unrecognised_answer_is_not_a_success() {
    let ledger = RecordingLedger::new();
    let report = relogin(&["day1", "relogin-unknown-answer"], &ledger);
    assert!(report.result.is_err());
    assert_eq!(report.password_submits, 1);
    assert!(!report.accepted);
    assert_eq!(ledger.accepted(), 0);
}

#[test]
fn no_submit_without_its_write_ahead_marker() {
    let ledger = RecordingLedger::refusing_sent();
    let report = relogin(&["day1", "trusted"], &ledger);
    assert!(report.result.is_err());
    assert_eq!(report.password_submits, 0);
    assert_eq!(authenticate_calls(&report), 1, "the submit never left");
}

#[test]
fn the_session_is_not_used_when_acceptance_cannot_be_recorded() {
    let ledger = RecordingLedger::refusing_accepted();
    let report = relogin(&["day1", "trusted"], &ledger);
    assert!(report.result.is_err());
    assert_eq!(report.password_submits, 1);
    assert!(!report.accepted);
    assert!(
        report
            .requests
            .iter()
            .all(|r| r.path != "/am/oauth2/access_token"),
        "the session the submit opened is not used"
    );
}

#[test]
fn no_trusted_device_no_relogin() {
    let ledger = RecordingLedger::new();
    let (bank, http) = activated(&["day1", "trusted"]);
    let report = block_on(login_relogin(&bank, &http, creds(), None, &ledger));
    assert!(matches!(report.result, Err(ConnectorError::ScaRequired)));
    assert!(report.requests.is_empty());
}

#[test]
fn nothing_is_sent_until_the_study_proves_it() {
    let ledger = RecordingLedger::new();
    let (bank, http) = replayed(&["day1", "trusted"]);
    let bank = bank.with_keypad(keypad());
    assert!(!crate::RELOGIN_ACTIVATED && !bank.relogin_activated);
    let report = block_on(login_relogin(
        &bank,
        &http,
        creds(),
        Some(session(20 * 60)),
        &ledger,
    ));
    assert!(matches!(report.result, Err(ConnectorError::ScaRequired)));
    assert!(report.requests.is_empty());
}

#[test]
fn an_unreadable_keypad_stops_before_the_password() {
    let ledger = RecordingLedger::new();
    let (bank, http) = replayed(&["day1", "trusted"]);
    // The compiled table, empty until fact 2 is measured.
    let mut bank = bank;
    bank.relogin_activated = true;
    let report = block_on(login_relogin(
        &bank,
        &http,
        creds(),
        Some(session(20 * 60)),
        &ledger,
    ));
    assert!(matches!(report.result, Err(ConnectorError::ScaRequired)));
    assert_eq!(report.password_submits, 0);
}

#[test]
fn a_live_session_needs_no_password() {
    let ledger = RecordingLedger::new();
    let (bank, http) = activated(&["day1", "sso"]);
    let report = block_on(login_relogin(
        &bank,
        &http,
        creds(),
        Some(session(60)),
        &ledger,
    ));
    report.result.expect("silent login");
    assert_eq!(report.password_submits, 0);
    assert_eq!(ledger.sent(), 0);
}

#[test]
fn no_secret_in_the_logs_of_a_relogin() {
    let ((), logs) = capture_logs(|| {
        let ledger = RecordingLedger::new();
        let creds = CredentialSet::new()
            .with("identifier", format!("identifier-{CANARY}"))
            .with("password", "13572468")
            .with("region", "99999");
        let (bank, http) = activated(&["day1", "relogin-refused"]);
        let report = block_on(login_relogin(
            &bank,
            &http,
            creds,
            Some(session(20 * 60)),
            &ledger,
        ));
        let err = match report.result {
            Ok(_) => panic!("expected a refusal"),
            Err(err) => err,
        };
        assert_no_canary(&err.to_string(), "error");
    });
    assert_no_canary(&logs, "logs");
    assert!(!logs.contains("13572468"));
}
