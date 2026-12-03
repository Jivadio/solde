// SPDX-License-Identifier: AGPL-3.0-or-later
//! Enable Banking against replayed Mock-ASPSP fixtures.

use std::path::PathBuf;
use std::sync::Arc;

use solde_connector_enable_banking::EnableBanking;
use solde_connector_sdk::http::{HttpClient, Url};
use solde_connector_sdk::testkit::{
    Scripted, ScriptedInteraction, assert_no_canary, assert_pending_became_booked,
    assert_sends_nothing, assert_session_has_no_credentials, block_on, canary_credentials,
    capture_logs, full_sync, interactive_redirect, login_unattended, replay_env,
};
use solde_connector_sdk::{
    AccountKind, Aspsp, BankConnector, ConnectorError, CredentialSet, NaiveDate, RedirectTarget,
    RemoteAccountId, RequestSigner, SecretString, SessionBlob, SigningError, TransactionStatus,
};

const CALLBACK: &str = "https://solde.invalid/api/v1/connectors/enable-banking/callback";

/// The signing key comes from the app; tests only need a deterministic
/// signer, since the SDK's own tests cover RS256.
struct FakeSigner;

impl RequestSigner for FakeSigner {
    fn sign_rs256(&self, _message: &[u8]) -> Result<Vec<u8>, SigningError> {
        Ok(vec![0xAA; 256])
    }
}

fn day(year: i32, month: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(year, month, day).expect("valid test date")
}

fn day1() -> NaiveDate {
    day(2026, 1, 15)
}

fn since() -> NaiveDate {
    day(2026, 1, 1)
}

fn bank(scenarios: &[&str]) -> (EnableBanking, HttpClient) {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures");
    let dirs: Vec<PathBuf> = scenarios.iter().map(|name| root.join(name)).collect();
    let (env, http) = replay_env(&dirs, day1());
    let env = env.with_signer(Arc::new(FakeSigner));
    (EnableBanking::new(env).expect("connector"), http)
}

fn credentials() -> CredentialSet {
    CredentialSet::new()
        .with("application_id", "app-0001")
        .with("aspsp_name", "Mock ASPSP")
        .with("aspsp_country", "FR")
}

fn target() -> RedirectTarget {
    RedirectTarget::new(
        Url::parse(CALLBACK).expect("valid callback URL"),
        SecretString::new("state-1"),
    )
}

fn consent<'a>(io: &'a ScriptedInteraction) -> solde_connector_sdk::LoginContext<'a> {
    interactive_redirect(io, credentials(), target())
}

fn callback(code: &str) -> String {
    format!("{CALLBACK}?code={code}&state=state-1")
}

fn session_blob(valid_until: &str) -> SessionBlob {
    SessionBlob::new(
        format!(
            r#"{{"session_id":"CANARY-7f3a9c-session","valid_until":"{valid_until}","application_id":"app-0001"}}"#
        )
        .into_bytes(),
    )
}

fn sync(scenarios: &[&str]) -> solde_connector_sdk::testkit::SyncRun {
    let (bank, _) = bank(scenarios);
    let io = ScriptedInteraction::new(vec![Scripted::Redirected(callback("auth-code-1"))]);
    block_on(full_sync(&bank, &consent(&io), None, since())).expect("sync")
}

/// The error of a login that must fail (`LoginOutcome` is not `Debug`).
fn login_error(
    result: Result<solde_connector_sdk::LoginOutcome, ConnectorError>,
) -> ConnectorError {
    match result {
        Ok(_) => panic!("the login should have failed"),
        Err(err) => err,
    }
}

fn broken_detail(err: ConnectorError) -> String {
    match err {
        ConnectorError::Broken { detail } => detail,
        other => panic!("unexpected error: {other:?}"),
    }
}

#[test]
fn day1_full_sync() {
    let (bank, http) = bank(&["day1"]);
    let io = ScriptedInteraction::new(vec![Scripted::Redirected(callback("auth-code-1"))]);
    let ctx = consent(&io);
    let run = block_on(full_sync(&bank, &ctx, None, since())).expect("sync");

    // One consent: `POST /auth` and its `/sessions` exchange are both marked.
    assert_eq!(ctx.sca_requests_sent(), 2);
    assert_eq!(ctx.challenge_attempts(), 1);

    assert_eq!(run.accounts.len(), 2);
    let checking = &run.accounts[0];
    assert_eq!(checking.remote_id.as_str(), "hash-chk");
    assert_eq!(checking.kind, AccountKind::Checking);
    assert_eq!(checking.balance_minor, Some(125_000), "EXPECTED wins");
    assert_eq!(
        checking.iban.as_deref(),
        Some("FR7600000000000000000000000")
    );
    let savings = &run.accounts[1];
    assert_eq!(savings.kind, AccountKind::Savings);
    assert_eq!(savings.balance_minor, Some(500_000));
    assert_eq!(savings.iban, None, "no IBAN on this account");

    let rows = &run.transactions[&checking.remote_id];
    assert_eq!(rows.len(), 4, "two pages and one pending row");
    assert_eq!(rows[0].amount_minor, -890);
    assert_eq!(rows[0].booking_date, day(2026, 1, 14));
    assert_eq!(rows[0].value_date, Some(day(2026, 1, 14)));
    assert_eq!(rows[0].label, "CARD PAYMENT / BAKERY");
    assert_eq!(rows[0].status, TransactionStatus::Booked);
    assert_eq!(rows[0].remote_id.as_deref(), Some("entry-1"));
    assert_eq!(rows[1].amount_minor, 250_000, "CRDT is positive");
    assert_eq!(rows[1].label, "SALARY / EMPLOYER");
    assert_eq!(rows[2].remote_id.as_deref(), Some("entry-3"), "page two");
    assert_eq!(rows[3].status, TransactionStatus::Pending);
    assert_eq!(
        rows[3].remote_id, None,
        "no entry reference on the pending row"
    );
    assert_eq!(rows[3].amount_minor, -1_250);
    assert!(run.transactions[&savings.remote_id].is_empty());

    // aspsps, auth, sessions, session, 2 details, 2 balances, 3 checking
    // pages, 2 savings pages.
    assert_eq!(http.request_count(), 13);
}

#[test]
fn unattended_reuses_a_valid_session() {
    let (bank, http) = bank(&["day1"]);
    let report = block_on(login_unattended(
        &bank,
        &http,
        Some(session_blob("2026-04-15T23:59:59Z")),
    ));
    let outcome = report.result.as_ref().expect("the session is reused");
    assert!(outcome.valid_until.is_some());
    assert!(report.requests.is_empty(), "no request without a need");
}

#[test]
fn unattended_with_a_known_expired_session_sends_nothing() {
    let (bank, http) = bank(&["day1"]);
    let report = block_on(login_unattended(
        &bank,
        &http,
        Some(session_blob("2026-01-10T00:00:00Z")),
    ));
    assert_eq!(
        report.result.as_ref().err(),
        Some(&ConnectorError::SessionExpired)
    );
    assert_sends_nothing(&report);
}

#[test]
fn unattended_without_a_session_is_sca() {
    let (bank, http) = bank(&["day1"]);
    let report = block_on(login_unattended(&bank, &http, None));
    assert_eq!(
        report.result.as_ref().err(),
        Some(&ConnectorError::ScaRequired)
    );
    assert_sends_nothing(&report);
}

#[test]
fn a_refused_consent_is_cancelled() {
    let (bank, _) = bank(&["cancelled"]);
    let io = ScriptedInteraction::new(vec![Scripted::Redirected(format!(
        "{CALLBACK}?error=access_denied&state=state-1"
    ))]);
    let result = block_on(bank.login(&consent(&io), None));
    assert_eq!(result.err(), Some(ConnectorError::ChallengeCancelled));
}

#[test]
fn an_expired_session_is_reported_even_with_a_future_expiry() {
    let (bank, _) = bank(&["expired"]);
    let result = block_on(bank.accounts(&session_blob("2026-04-15T23:59:59Z")));
    assert_eq!(result.err(), Some(ConnectorError::SessionExpired));
}

#[test]
fn duplicate_entry_references_keep_both_rows() {
    let run = sync(&["day1", "duplicates"]);
    let checking = &run.accounts[0];
    let twins: Vec<_> = run.transactions[&checking.remote_id]
        .iter()
        .filter(|row| row.label == "CARD PAYMENT COFFEE")
        .collect();
    assert_eq!(twins.len(), 2, "both twins survive");
    assert_eq!(
        twins[0].remote_id, twins[1].remote_id,
        "one synthetic id for the pair"
    );
    assert_eq!(twins[0].occurrence_index, Some(0));
    assert_eq!(twins[1].occurrence_index, Some(1));
    assert!(
        twins[0]
            .remote_id
            .as_deref()
            .is_some_and(|id| id.starts_with("syn2:"))
    );
}

#[test]
fn a_transaction_without_any_date_is_dropped() {
    let run = sync(&["day1", "no-date"]);
    let checking = &run.accounts[0];
    let rows = &run.transactions[&checking.remote_id];
    assert!(
        rows.iter().all(|row| row.label != "NO DATE"),
        "an undated row never enters the ledger"
    );
    assert!(
        rows.iter()
            .any(|row| row.remote_id.as_deref() == Some("dated-1"))
    );
}

#[test]
fn transaction_ids_are_stable_across_runs() {
    let ids = |run: &solde_connector_sdk::testkit::SyncRun| {
        run.transactions
            .values()
            .flatten()
            .map(|row| (row.remote_id.clone(), row.occurrence_index))
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(&sync(&["day1"])), ids(&sync(&["day1"])));
}

#[test]
fn the_session_holds_no_credentials() {
    let (bank, _) = bank(&["day1"]);
    // Canary values everywhere, except the application id: it is the JWT
    // `kid`, a public identifier the session must remember for unattended
    // syncs.
    let credentials = canary_credentials(&bank.manifest())
        .with("application_id", "app-0001")
        // The ASPSP lookup is a real request: use the fixture's bank.
        .with("aspsp_name", "Mock ASPSP")
        .with("aspsp_country", "FR");
    let io = ScriptedInteraction::new(vec![Scripted::Redirected(callback("auth-code-1"))]);
    let ctx = interactive_redirect(&io, credentials, target());
    let outcome = block_on(bank.login(&ctx, None)).expect("login");
    assert_session_has_no_credentials(&outcome.session, &bank.manifest());
}

#[test]
fn no_canary_in_logs() {
    let (bank, _) = bank(&["day1"]);
    let io = ScriptedInteraction::new(vec![Scripted::Redirected(callback("auth-code-1"))]);
    let (result, logs) = capture_logs(|| block_on(full_sync(&bank, &consent(&io), None, since())));
    assert!(result.is_ok());
    assert_no_canary(&logs, "logs");
}

/// The application key parses and the connector builds. The consent itself
/// must be driven by a running Solde (`SOLDE_PUBLIC_URL` and the callback
/// route), so it is not exercised here; see the protocol document.
///
/// Needs `SOLDE_LIVE_APPLICATION_ID`, `SOLDE_LIVE_ASPSP_NAME`,
/// `SOLDE_LIVE_ASPSP_COUNTRY` and `SOLDE_LIVE_PRIVATE_KEY` (a PKCS#8 PEM).
#[test]
#[ignore = "needs SOLDE_LIVE_* credentials, no network"]
fn live_key_parses_and_builds_the_connector() {
    let Some(creds) =
        solde_connector_sdk::testkit::live_credentials(&bank_manifest(), "SOLDE_LIVE")
    else {
        return;
    };
    let key = solde_connector_sdk::RsaSigner::from_pkcs8_pem(
        creds.expose("private_key").expect("private key"),
    )
    .expect("PKCS#8 key");
    let env = solde_connector_sdk::testkit::live_env(solde_connector_sdk::Tz::UTC)
        .with_signer(Arc::new(key));
    let bank = EnableBanking::new(env).expect("connector");
    assert_eq!(bank_manifest().id, bank.manifest().id);
}

fn bank_manifest() -> solde_connector_sdk::ConnectorManifest {
    solde_connector_enable_banking::manifest()
}

#[test]
fn a_server_error_during_consent_is_network() {
    let (bank, _) = bank(&["server-error"]);
    let io = ScriptedInteraction::new(vec![]);
    let result = block_on(bank.login(&consent(&io), None));
    assert!(
        matches!(result, Err(ConnectorError::Network(_))),
        "a transient outage is retried, not reported as a broken connector"
    );
}

#[test]
fn an_unreadable_session_is_expired() {
    let (bank, http) = bank(&["day1"]);
    let report = block_on(login_unattended(
        &bank,
        &http,
        Some(SessionBlob::new(b"not json".to_vec())),
    ));
    assert_eq!(
        report.result.as_ref().err(),
        Some(&ConnectorError::SessionExpired)
    );
    assert_sends_nothing(&report);
}

#[test]
fn an_interactive_login_reuses_a_valid_session() {
    let (bank, http) = bank(&["day1"]);
    let io = ScriptedInteraction::new(vec![]);
    let outcome = block_on(bank.login(&consent(&io), Some(session_blob("2026-04-15T23:59:59Z"))))
        .expect("the session is reused");
    assert!(outcome.valid_until.is_some());
    assert_eq!(http.request_count(), 0, "no request is needed");
    assert_eq!(io.count(), 0, "no challenge is shown");
}

#[test]
fn a_session_without_an_expiry_is_broken() {
    let (bank, _) = bank(&["no-expiry"]);
    let io = ScriptedInteraction::new(vec![Scripted::Redirected(callback("auth-code-1"))]);
    let result = block_on(bank.login(&consent(&io), None));
    assert!(
        matches!(result, Err(ConnectorError::Broken { .. })),
        "a session we cannot date would break the renewal notices"
    );
}

/// The exact body hash in `consent-cap/01-auth.json` only matches when the
/// connector asks for 90 days minus the clock-skew margin, not the old 180.
#[test]
fn the_consent_asks_for_the_banks_maximum() {
    let (bank, _) = bank(&["consent-cap"]);
    let io = ScriptedInteraction::new(vec![Scripted::Redirected(callback("auth-code-1"))]);
    let outcome = block_on(bank.login(&consent(&io), None)).expect("login");
    assert!(outcome.valid_until.is_some());
}

#[test]
fn a_bank_absent_from_aspsps_is_broken() {
    let (bank, _) = bank(&["missing-bank"]);
    let io = ScriptedInteraction::new(vec![Scripted::Redirected(callback("auth-code-1"))]);
    let detail = broken_detail(login_error(block_on(bank.login(&consent(&io), None))));
    assert!(detail.contains("not in GET /aspsps"), "{detail}");
}

#[test]
fn a_bank_without_a_consent_validity_is_broken() {
    let (bank, _) = bank(&["zero-validity"]);
    let io = ScriptedInteraction::new(vec![Scripted::Redirected(callback("auth-code-1"))]);
    let detail = broken_detail(login_error(block_on(bank.login(&consent(&io), None))));
    assert!(detail.contains("no maximum consent validity"), "{detail}");
}

#[test]
fn the_bank_list_names_the_aspsps_the_application_can_use() {
    let (bank, _) = bank(&["day1"]);
    // A lower-case country is normalized; the fixture expects `country=FR`.
    let banks = block_on(bank.aspsps(&credentials(), Some("fr"))).expect("aspsps");
    assert_eq!(
        banks,
        vec![Aspsp {
            name: "Mock ASPSP".to_owned(),
            country: "FR".to_owned(),
        }]
    );
}

#[test]
fn the_bank_list_leaves_out_banks_that_cannot_be_consented_to() {
    let (bank, _) = bank(&["zero-validity"]);
    let banks = block_on(bank.aspsps(&credentials(), Some("FR"))).expect("aspsps");
    assert!(banks.is_empty(), "no consent validity, no entry: {banks:?}");
}

#[test]
fn a_vendor_error_code_is_kept_but_its_message_is_not() {
    let (bank, _) = bank(&["refused-code"]);
    let io = ScriptedInteraction::new(vec![Scripted::Redirected(callback("auth-code-1"))]);
    let detail = broken_detail(login_error(block_on(bank.login(&consent(&io), None))));
    assert!(detail.contains("422: REDIRECT_URI_NOT_ALLOWED"), "{detail}");
    assert!(!detail.contains("FR76"), "no request value: {detail}");
    assert!(!detail.contains("free text"), "no vendor text: {detail}");
}

#[test]
fn free_text_is_not_taken_for_an_error_code() {
    let (bank, _) = bank(&["refused-text"]);
    let io = ScriptedInteraction::new(vec![Scripted::Redirected(callback("auth-code-1"))]);
    let detail = broken_detail(login_error(block_on(bank.login(&consent(&io), None))));
    assert_eq!(detail, "bank refused the request (422)");
}

#[test]
fn a_pending_transaction_becomes_booked() {
    let account = RemoteAccountId::new("hash-chk");
    let before = {
        let (bank, _) = bank(&["pending"]);
        block_on(bank.transactions(&session_blob("2026-04-15T23:59:59Z"), &account, since()))
            .expect("pending run")
    };
    let after = {
        let (bank, _) = bank(&["booked"]);
        block_on(bank.transactions(&session_blob("2026-04-15T23:59:59Z"), &account, since()))
            .expect("booked run")
    };
    assert_pending_became_booked(&before, &after);
}
