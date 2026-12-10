// SPDX-License-Identifier: AGPL-3.0-or-later
//! Trade Republic against replayed HTTP and WebSocket fixtures, using the SDK
//! testkit. Nothing here reaches the network, and no value is a real account:
//! every ISIN, phone number and code is obviously fake.

use std::path::PathBuf;

use solde_connector_sdk::http::{HttpClient, Method, RequestSummary};
use solde_connector_sdk::testkit::{
    Scripted, ScriptedInteraction, assert_ids_stable, assert_no_canary, assert_sends_nothing,
    assert_session_has_no_credentials, assert_unique_ids, block_on, capture_logs,
    check_session_holds_no_credentials, full_sync, interactive, login_unattended, replay_env,
    replay_ws,
};
use solde_connector_sdk::{
    AccountKind, BankConnector, Challenge, ConnectorError, CredentialSet, NaiveDate,
    RemoteAccountId, SessionBlob,
};
use solde_connector_trade_republic::{TradeRepublic, manifest};

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures")
}

/// The day the fixtures were "recorded".
fn day() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 1, 15).expect("valid date")
}

fn since() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 1, 1).expect("valid date")
}

/// A connector replaying `http` (a directory under `fixtures/http/`) and,
/// when given, `ws` (under `fixtures/ws/`).
fn connector(http: &str, ws: Option<&str>) -> (TradeRepublic, HttpClient) {
    let (mut env, client) = replay_env(&[fixtures().join("http").join(http)], day());
    if let Some(ws) = ws {
        env = env.with_ws(replay_ws(fixtures().join("ws").join(ws)));
    }
    (TradeRepublic::new(env), client)
}

fn credentials() -> CredentialSet {
    CredentialSet::new()
        .with("phone", "not-a-real-phone")
        .with("pin", "not-a-real-pin")
}

fn req(method: Method, path: &str) -> RequestSummary {
    RequestSummary {
        method,
        path: path.to_owned(),
    }
}

fn account() -> RemoteAccountId {
    RemoteAccountId::new("SEC-0001")
}

#[test]
fn full_replay() {
    let (bank, http) = connector("login", Some("sync"));
    let io = ScriptedInteraction::new(vec![Scripted::Code("123456".to_owned())]);
    let run = block_on(full_sync(
        &bank,
        &interactive(&io, credentials()),
        None,
        since(),
    ))
    .expect("sync succeeds");
    assert_eq!(
        io.challenges(),
        [Challenge::Otp {
            label: "Authenticator code for Trade Republic".to_owned()
        }]
    );

    assert_eq!(run.accounts.len(), 2);
    let cash = run
        .accounts
        .iter()
        .find(|a| a.kind == AccountKind::Checking)
        .expect("cash account");
    assert_eq!(cash.remote_id, RemoteAccountId::new("cash:CASH-0001"));
    assert_eq!(cash.name, "TR Cash");
    assert_eq!(cash.balance_minor, Some(123_456), "from the cash topic");
    let securities = run
        .accounts
        .iter()
        .find(|a| a.kind == AccountKind::Investment)
        .expect("securities account");
    assert_eq!(securities.remote_id, account());
    assert_eq!(securities.name, "TR Titres");
    assert_eq!(securities.balance_minor, None);

    let transactions = &run.transactions[&RemoteAccountId::new("cash:CASH-0001")];
    assert_eq!(transactions.len(), 2, "the split is not a cash movement");
    assert_eq!(transactions[0].amount_minor, -4_290);
    assert_eq!(
        transactions[0].label,
        "Buy EXAMPLE WORLD INDEX FUND Savings plan"
    );
    assert_eq!(transactions[1].amount_minor, 1_234);
    assert_eq!(transactions[0].remote_id.as_deref(), Some("ev-0001"));
    assert!(
        transactions.iter().all(|row| row.booking_date >= since()),
        "page 2 carried a row before `since`: it is dropped"
    );
    assert_unique_ids(transactions);
    assert!(
        run.transactions[&account()].is_empty(),
        "the securities account has no timeline of its own"
    );

    let positions = &run.positions[&account()];
    assert_eq!(positions.len(), 2);
    assert_eq!(positions[0].quantity.to_string(), "12.5");
    assert_eq!(
        positions[0].unit_price.map(|price| price.to_string()),
        Some("98.4".to_owned())
    );
    assert_eq!(
        positions[0].unit_cost.map(|cost| cost.to_string()),
        Some("90".to_owned())
    );

    let quotes = &run.quotes[&account()];
    assert_eq!(quotes.len(), 2);
    assert_eq!(quotes[0].isin, "XX0000000001");
    assert_eq!(quotes[0].price.to_string(), "99.1");
    assert_eq!(quotes[1].price.to_string(), "124.05");
    assert!(quotes.iter().all(|quote| quote.quoted_at.is_some()));

    assert_eq!(
        http.requests(),
        vec![
            req(Method::Post, "/api/v2/auth/web/login"),
            req(Method::Get, "/api/v2/auth/web/login/processes/proc-0001"),
            req(
                Method::Post,
                "/api/v2/auth/web/login/processes/proc-0001/authenticator-verification"
            ),
            req(Method::Get, "/api/v2/auth/web/login/processes/proc-0001"),
            req(Method::Post, "/api/v2/auth/web/session"),
        ]
    );
}

#[test]
fn an_account_pair_without_a_cash_number_fails_the_sync() {
    let (bank, _) = connector("login", Some("no-cash"));
    let io = ScriptedInteraction::new(vec![Scripted::Code("123456".to_owned())]);
    let outcome = block_on(bank.login(&interactive(&io, credentials()), None)).expect("login");
    let error = block_on(bank.accounts(&outcome.session)).expect_err("no cash account number");
    assert!(
        matches!(error, ConnectorError::Broken { .. }),
        "the connector never invents an id: {error:?}"
    );
}

#[test]
fn the_same_fixtures_give_the_same_ids() {
    let a = {
        let (bank, _) = connector("login", Some("sync"));
        let io = ScriptedInteraction::new(vec![Scripted::Code("123456".to_owned())]);
        block_on(full_sync(
            &bank,
            &interactive(&io, credentials()),
            None,
            since(),
        ))
        .expect("first sync")
    };
    let b = {
        let (bank, _) = connector("login", Some("sync"));
        let io = ScriptedInteraction::new(vec![Scripted::Code("123456".to_owned())]);
        block_on(full_sync(
            &bank,
            &interactive(&io, credentials()),
            None,
            since(),
        ))
        .expect("second sync")
    };
    assert_ids_stable(&a.all_transactions(), &b.all_transactions());
}

#[test]
fn an_unattended_login_without_a_session_sends_nothing() {
    let (bank, http) = connector("login", None);
    let report = block_on(login_unattended(&bank, &http, None));
    assert_eq!(
        report.result.as_ref().err().cloned(),
        Some(ConnectorError::ScaRequired)
    );
    assert_sends_nothing(&report);
}

#[test]
fn an_unattended_login_reuses_a_saved_session() {
    let (bank, http) = connector("reuse", None);
    let previous = SessionBlob::new(
        br#"{"cookies":{"tr_refresh":"refresh-1","tr_subject":"subject-1"}}"#.to_vec(),
    );
    let report = block_on(login_unattended(&bank, &http, Some(previous)));
    assert!(report.result.is_ok(), "the refresh is not a 2FA trigger");
    assert_eq!(
        report.requests,
        vec![req(Method::Post, "/api/v2/auth/web/session")]
    );
}

#[test]
fn an_unattended_login_stops_when_the_session_is_refused() {
    let (bank, http) = connector("expired", None);
    let previous = SessionBlob::new(
        br#"{"cookies":{"tr_refresh":"refresh-1","tr_subject":"subject-1"}}"#.to_vec(),
    );
    let report = block_on(login_unattended(&bank, &http, Some(previous)));
    assert_eq!(
        report.result.as_ref().err().cloned(),
        Some(ConnectorError::ScaRequired)
    );
    assert_eq!(
        report.requests,
        vec![req(Method::Post, "/api/v2/auth/web/session")],
        "nothing that could ask for a code was sent"
    );
}

#[test]
fn an_unattended_refresh_server_error_is_retryable() {
    let (bank, http) = connector("outage", None);
    let previous = SessionBlob::new(
        br#"{"cookies":{"tr_refresh":"refresh-1","tr_subject":"subject-1"}}"#.to_vec(),
    );
    let report = block_on(login_unattended(&bank, &http, Some(previous)));
    assert!(
        matches!(
            report.result.as_ref().err(),
            Some(ConnectorError::Network(_))
        ),
        "a 5xx is transient, not a broken connector"
    );
    assert_eq!(
        report.requests,
        vec![req(Method::Post, "/api/v2/auth/web/session")],
        "nothing that could ask for a code was sent"
    );
}

#[test]
fn the_in_app_confirmation_is_asked_when_there_is_no_authenticator() {
    let (bank, _) = connector("app-validation", None);
    let io = ScriptedInteraction::new(vec![Scripted::Validated]);
    let outcome = block_on(bank.login(&interactive(&io, credentials()), None)).expect("login");
    assert_eq!(
        io.challenges(),
        [Challenge::AppValidation {
            label: "Confirm the login in the Trade Republic app".to_owned()
        }]
    );
    assert_session_has_no_credentials(&outcome.session, &manifest());
}

#[test]
fn the_in_app_confirmation_closes_the_dialog_by_itself() {
    let (bank, _) = connector("app-validation", None);
    // The user never clicks: the bank's confirmation must end the login.
    let io = ScriptedInteraction::new(vec![Scripted::Wait]);
    let outcome = block_on(bank.login(&interactive(&io, credentials()), None)).expect("login");
    assert_eq!(io.count(), 1, "the challenge was raised once");
    assert_session_has_no_credentials(&outcome.session, &manifest());
}

#[test]
fn login_secrets_never_reach_the_logs_or_the_session() {
    let (bank, _) = connector("login", None);
    let ((), logs) = capture_logs(|| block_on(check_session_holds_no_credentials(&bank)));
    assert_no_canary(&logs, "logs");
}

#[test]
fn a_login_is_required_when_the_session_blob_is_unreadable() {
    let (bank, http) = connector("login", None);
    let garbage = SessionBlob::new(b"not json".to_vec());
    let report = block_on(login_unattended(&bank, &http, Some(garbage)));
    assert_eq!(
        report.result.as_ref().err().cloned(),
        Some(ConnectorError::ScaRequired)
    );
    assert_sends_nothing(&report);
}
