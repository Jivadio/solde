// SPDX-License-Identifier: AGPL-3.0-or-later
//! La Banque Postale against the replayed T2 fixtures, using the SDK testkit.
//! Nothing here reaches the network, and no value is a real account: every
//! number, balance, date and label is the fixtures' invention.

use std::path::PathBuf;

use solde_connector_banque_postale::{BanquePostale, manifest};
use solde_connector_sdk::http::{HttpClient, Method, RequestSummary};
use solde_connector_sdk::testkit::{
    Scripted, ScriptedInteraction, assert_ids_stable, assert_no_canary, assert_sends_nothing,
    assert_session_has_no_credentials, assert_twins_preserved, assert_unique_ids, block_on,
    canary_credentials, capture_logs, full_sync, interactive, live_credentials, live_env,
    login_unattended, replay_env,
};
use solde_connector_sdk::{
    AccountKind, BankConnector, Challenge, ConnectorError, CredentialSet, NaiveDate,
    RemoteAccountId, SessionBlob, Tz,
};

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures")
}

/// The bank's pages in the fixtures were served in October 2026.
fn day() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 10, 20).expect("valid date")
}

fn since() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 9, 1).expect("valid date")
}

/// A connector replaying `dirs` (overlaid in order) with a clock fixed at
/// `day()`, and the HTTP client to inspect its requests.
fn connector(dirs: &[&str]) -> (BanquePostale, HttpClient) {
    let paths: Vec<PathBuf> = dirs.iter().map(|dir| fixtures().join(dir)).collect();
    let (env, http) = replay_env(&paths, day());
    (BanquePostale::new(env), http)
}

fn credentials() -> CredentialSet {
    CredentialSet::new()
        .with("username", "jane.doe")
        .with("code", "123456")
}

/// A saved session, as the connector writes it: cookies and nothing else.
fn saved_session() -> SessionBlob {
    SessionBlob::new(br#"{"cookies":{"LBPSESSION":"CANARY-7f3a9c"}}"#.to_vec())
}

fn account(number: &str) -> RemoteAccountId {
    RemoteAccountId::new(number)
}

fn req(method: Method, path: &str) -> RequestSummary {
    RequestSummary {
        method,
        path: path.to_owned(),
    }
}

const SYNTHESIS_CHECKING: &str =
    "/voscomptes/canalXHTML/comptesCommun/synthese_ccp/afficheSyntheseCCP-synthese_ccp.ea";
const SYNTHESIS_SAVINGS: &str =
    "/voscomptes/canalXHTML/comptesCommun/synthese_ep/afficheSyntheseEP-synthese_ep.ea";
const CHECKING_STATEMENT: &str = "/voscomptes/canalXHTML/CCP/releves_ccp/init-releve_ccp.ea";
const SAVINGS_STATEMENT: &str = "/voscomptes/canalXHTML/CNE/releveCNE/init-releve_cne.ea";

#[test]
fn full_replay() {
    let (bank, http) = connector(&["login-ok"]);
    let io = ScriptedInteraction::new(vec![]);
    let run = block_on(full_sync(
        &bank,
        &interactive(&io, credentials()),
        None,
        since(),
    ))
    .expect("sync succeeds");
    assert_eq!(io.count(), 0, "a trusted device asks for no approval");

    assert_eq!(run.accounts.len(), 3);
    let checking = &run.accounts[0];
    assert_eq!(checking.remote_id, account("00000000001"));
    assert_eq!(checking.kind, AccountKind::Checking);
    assert_eq!(checking.name, "Compte Bancaire");
    assert_eq!(checking.balance_minor, Some(-123_456), "an overdraft");
    assert_eq!(checking.iban, None, "the bank exposes no IBAN");
    let savings = &run.accounts[1];
    assert_eq!(savings.remote_id, account("00000000002"));
    assert_eq!(savings.kind, AccountKind::Savings);
    assert_eq!(savings.name, "Livret A");
    assert_eq!(savings.balance_minor, Some(1_000_000));
    let lep = &run.accounts[2];
    assert_eq!(lep.remote_id, account("00000000003"));
    assert_eq!(lep.name, "Livret d'Épargne Populaire");
    assert_eq!(lep.balance_minor, Some(500_000));

    let checking_rows = &run.transactions[&account("00000000001")];
    assert_eq!(checking_rows.len(), 7, "both statement pages");
    assert_eq!(checking_rows[0].amount_minor, -85_000);
    assert_eq!(checking_rows[0].label, "TRANSFER RENT OCTOBER");
    assert_eq!(
        checking_rows[4].amount_minor, 250_000,
        "the salary is a credit"
    );
    assert!(
        checking_rows.iter().all(|row| row.booking_date >= since()),
        "a row older than `since` was dropped"
    );
    assert_unique_ids(checking_rows);
    assert_twins_preserved(checking_rows, 1);

    let savings_rows = &run.transactions[&account("00000000002")];
    assert_eq!(savings_rows.len(), 2);
    assert_eq!(savings_rows[0].amount_minor, 1_240);
    let lep_rows = &run.transactions[&account("00000000003")];
    assert_eq!(lep_rows.len(), 1);

    assert_eq!(
        http.requests(),
        vec![
            req(Method::Get, "/voscomptes/canalXHTML/identif.ea"),
            req(Method::Get, "/wsost/OstBrokerWeb/loginform"),
            req(Method::Post, "/wsost/OstBrokerWeb/auth"),
            req(Method::Get, "/voscomptes/canalXHTML/identif.ea"),
            req(Method::Get, SYNTHESIS_CHECKING),
            req(Method::Get, SYNTHESIS_CHECKING),
            req(Method::Get, SYNTHESIS_SAVINGS),
            req(Method::Get, CHECKING_STATEMENT),
            req(Method::Get, CHECKING_STATEMENT),
            req(Method::Get, SAVINGS_STATEMENT),
            req(Method::Get, SAVINGS_STATEMENT),
        ],
        "one login, two synthesis reads, then each statement page once"
    );
}

#[test]
fn the_mobile_approval_is_requested_and_closes_by_itself() {
    let (bank, http) = connector(&["login-ok", "challenge"]);
    // The user never clicks: the bank's approval must end the login.
    let io = ScriptedInteraction::new(vec![Scripted::Wait]);
    let outcome = block_on(bank.login(&interactive(&io, credentials()), None)).expect("login");
    assert_eq!(
        io.challenges(),
        [Challenge::AppValidation {
            label: "Confirm the login in the La Banque Postale app".to_owned()
        }]
    );
    assert_session_has_no_credentials(&outcome.session, &manifest());
    assert_eq!(
        http.requests()
            .into_iter()
            .filter(|request| request.method == Method::Post)
            .count(),
        1,
        "the authentication POST is never replayed"
    );
    assert_eq!(
        http.request_count(),
        8,
        "entry, form, one POST, notice, waiting page, two polls and the landing page"
    );
}

#[test]
fn a_refused_approval_times_out() {
    let (bank, _) = connector(&["login-ok", "refused"]);
    let io = ScriptedInteraction::new(vec![Scripted::Wait]);
    let error = block_on(bank.login(&interactive(&io, credentials()), None))
        .map(|_| ())
        .expect_err("the bank never approved");
    assert_eq!(error, ConnectorError::ChallengeTimeout);
}

#[test]
fn a_user_cancelling_the_dialog_cancels_the_login() {
    let (bank, _) = connector(&["login-ok", "challenge"]);
    let io = ScriptedInteraction::new(vec![Scripted::Fail(
        solde_connector_sdk::InteractionError::Cancelled,
    )]);
    let error = block_on(bank.login(&interactive(&io, credentials()), None))
        .map(|_| ())
        .expect_err("the user cancelled");
    assert_eq!(error, ConnectorError::ChallengeCancelled);
}

#[test]
fn wrong_credentials_are_never_reposted() {
    let (bank, http) = connector(&["login-ok", "auth-failed"]);
    let io = ScriptedInteraction::new(vec![]);
    let error = block_on(bank.login(&interactive(&io, credentials()), None))
        .map(|_| ())
        .expect_err("the form was re-rendered");
    assert_eq!(error, ConnectorError::AuthFailed);
    assert_eq!(
        http.requests()
            .into_iter()
            .filter(|request| request.method == Method::Post)
            .count(),
        1
    );
}

#[test]
fn a_refused_login_parameter_is_an_authentication_failure() {
    let (bank, _) = connector(&["login-ok", "auth-param-refused"]);
    let io = ScriptedInteraction::new(vec![]);
    let error = block_on(bank.login(&interactive(&io, credentials()), None))
        .map(|_| ())
        .expect_err("the bank refused the login");
    assert_eq!(error, ConnectorError::AuthFailed);
}

#[test]
fn an_unknown_login_parameter_is_an_upstream_error() {
    let (bank, _) = connector(&["login-ok", "auth-param-other"]);
    let io = ScriptedInteraction::new(vec![]);
    let error = block_on(bank.login(&interactive(&io, credentials()), None))
        .map(|_| ())
        .expect_err("the bank refused without judging the credentials");
    assert!(
        matches!(error, ConnectorError::Network(_)),
        "a WAF/SSO refusal is never AuthFailed: {error:?}"
    );
}

#[test]
fn a_blocked_entry_point_never_sends_credentials() {
    let (bank, http) = connector(&["login-ok", "entry-blocked"]);
    let io = ScriptedInteraction::new(vec![]);
    let error = block_on(bank.login(&interactive(&io, credentials()), None))
        .map(|_| ())
        .expect_err("the entry point refused access");
    assert!(matches!(error, ConnectorError::Network(_)));
    assert_eq!(
        http.requests(),
        vec![req(Method::Get, "/voscomptes/canalXHTML/identif.ea")],
        "no form was read, no POST was sent"
    );
}

#[test]
fn a_malformed_code_fails_before_the_post() {
    let (bank, http) = connector(&["login-ok"]);
    let io = ScriptedInteraction::new(vec![]);
    let credentials = CredentialSet::new()
        .with("username", "jane.doe")
        .with("code", "12ab56");
    let error = block_on(bank.login(&interactive(&io, credentials), None))
        .map(|_| ())
        .expect_err("a non-numeric code never authenticates");
    assert_eq!(error, ConnectorError::AuthFailed);
    assert_eq!(
        http.requests(),
        vec![
            req(Method::Get, "/voscomptes/canalXHTML/identif.ea"),
            req(Method::Get, "/wsost/OstBrokerWeb/loginform"),
        ],
        "the login POST must never be replayed with a code that cannot work"
    );
}

#[test]
fn a_dead_session_is_reported() {
    let (bank, http) = connector(&["login-ok", "expired"]);
    let error = block_on(bank.accounts(&saved_session())).expect_err("the session is dead");
    assert_eq!(error, ConnectorError::SessionExpired);
    assert_eq!(http.requests(), vec![req(Method::Get, SYNTHESIS_CHECKING)]);
}

#[test]
fn a_dead_session_that_renders_the_login_form_is_reported() {
    let (bank, _) = connector(&["login-ok", "expired-form"]);
    let error = block_on(bank.accounts(&saved_session())).expect_err("the session is dead");
    assert_eq!(error, ConnectorError::SessionExpired);
}

#[test]
fn a_server_error_is_retried_once_then_reported() {
    let (bank, http) = connector(&["login-ok", "server-error"]);
    let error = block_on(bank.accounts(&saved_session())).expect_err("the bank stays down");
    assert!(matches!(error, ConnectorError::Network(_)));
    assert_eq!(
        http.requests(),
        vec![
            req(Method::Get, SYNTHESIS_CHECKING),
            req(Method::Get, SYNTHESIS_CHECKING),
        ],
        "exactly one idempotent retry"
    );
}

#[test]
fn the_savings_statement_falls_back_to_its_frame() {
    let (bank, _) = connector(&["login-ok", "savings-fallback"]);
    let io = ScriptedInteraction::new(vec![]);
    let run = block_on(full_sync(
        &bank,
        &interactive(&io, credentials()),
        None,
        since(),
    ))
    .expect("sync succeeds");
    let savings = &run.transactions[&account("00000000002")];
    assert_eq!(savings.len(), 2);
    assert_eq!(savings[0].label, "INTEREST PAYMENT");
}

#[test]
fn an_explicit_empty_message_reads_as_no_transactions() {
    let (bank, _) = connector(&["login-ok", "empty-history"]);
    let io = ScriptedInteraction::new(vec![]);
    let run = block_on(full_sync(
        &bank,
        &interactive(&io, credentials()),
        None,
        since(),
    ))
    .expect("sync succeeds");
    assert!(run.transactions[&account("00000000001")].is_empty());
    assert_eq!(run.transactions[&account("00000000002")].len(), 2);
}

#[test]
fn a_cardless_synthesis_is_never_an_empty_account_list() {
    let (bank, _) = connector(&["login-ok", "cardless-synthesis"]);
    let error = block_on(bank.accounts(&saved_session())).expect_err("a maintenance page");
    assert!(
        matches!(error, ConnectorError::Broken { .. }),
        "never a snapshot that reads as `closed`: {error:?}"
    );
}

#[test]
fn an_unknown_product_is_never_a_skipped_account() {
    let (bank, _) = connector(&["login-ok", "unknown-product"]);
    let error = block_on(bank.accounts(&saved_session())).expect_err("Compte Titres");
    assert!(matches!(error, ConnectorError::Broken { .. }));
}

#[test]
fn an_unattended_login_without_a_session_sends_nothing() {
    let (bank, http) = connector(&["login-ok"]);
    let report = block_on(login_unattended(&bank, &http, None));
    assert_eq!(
        report.result.as_ref().err().cloned(),
        Some(ConnectorError::ScaRequired)
    );
    assert_sends_nothing(&report);
}

#[test]
fn an_unattended_login_stops_when_the_session_is_dead() {
    let (bank, http) = connector(&["login-ok", "expired"]);
    let report = block_on(login_unattended(&bank, &http, Some(saved_session())));
    assert_eq!(
        report.result.as_ref().err().cloned(),
        Some(ConnectorError::ScaRequired),
        "a fresh login is a user decision"
    );
    assert_eq!(
        report.requests,
        vec![req(Method::Get, SYNTHESIS_CHECKING)],
        "nothing that could ask for a push was sent"
    );
}

#[test]
fn an_unreadable_session_blob_asks_for_a_login() {
    let (bank, http) = connector(&["login-ok"]);
    let garbage = SessionBlob::new(b"not json".to_vec());
    let report = block_on(login_unattended(&bank, &http, Some(garbage)));
    assert_eq!(
        report.result.as_ref().err().cloned(),
        Some(ConnectorError::ScaRequired)
    );
    assert_sends_nothing(&report);
}

#[test]
fn the_same_fixtures_give_the_same_ids() {
    let run = || {
        let (bank, _) = connector(&["login-ok"]);
        let io = ScriptedInteraction::new(vec![]);
        block_on(full_sync(
            &bank,
            &interactive(&io, credentials()),
            None,
            since(),
        ))
        .expect("sync succeeds")
    };
    assert_ids_stable(&run().all_transactions(), &run().all_transactions());
}

#[test]
fn login_secrets_never_reach_the_logs_or_the_session() {
    // A real login keeps no credential in the session it returns.
    let (bank, _) = connector(&["login-ok"]);
    let io = ScriptedInteraction::new(vec![]);
    let outcome = block_on(bank.login(&interactive(&io, credentials()), None)).expect("login");
    assert_session_has_no_credentials(&outcome.session, &manifest());

    // A login attempted with canary credentials fails (the code is not six
    // digits), and neither the error nor the logs carry them. This is the
    // equivalent of `check_session_holds_no_credentials` for a login that
    // must judge the stored code before sending it.
    let (bank, _) = connector(&["login-ok"]);
    let credentials = canary_credentials(&manifest());
    let (result, logs) = capture_logs(|| {
        let io = ScriptedInteraction::new(vec![]);
        block_on(bank.login(&interactive(&io, credentials), None))
    });
    let error = result
        .map(|_| ())
        .expect_err("canary credentials never authenticate");
    assert_eq!(error, ConnectorError::AuthFailed);
    assert_no_canary(&format!("{error} {error:?}"), "the error");
    assert_no_canary(&logs, "logs");
}

/// Run against a real account, on your machine only:
/// `SOLDE_LIVE_USERNAME=... SOLDE_LIVE_CODE=... cargo test -p solde-connector-banque-postale -- --ignored live`.
/// The code is the six-digit keypad code. Never commit credentials or raw
/// recordings; `testkit::record_env` writes outside the repository.
#[test]
#[ignore = "needs a real account and network"]
fn live_against_your_own_account() {
    let Some(credentials) = live_credentials(&manifest(), "SOLDE_LIVE") else {
        return;
    };
    let bank = BanquePostale::new(live_env(Tz::Europe__Paris));
    let io = ScriptedInteraction::new(vec![Scripted::Wait]);
    let result = block_on(bank.login(&interactive(&io, credentials), None));
    // Report only the outcome, never data.
    println!(
        "login: {}",
        result
            .map(|_| "ok".to_owned())
            .unwrap_or_else(|error| error.to_string())
    );
}
