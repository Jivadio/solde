// SPDX-License-Identifier: AGPL-3.0-or-later
//! La Banque Postale against replayed HTTP fixtures and a scripted browser,
//! using the SDK testkit. Nothing here reaches the network, and no value is a
//! real account: every number, balance, date and label is the fixtures'
//! invention.

use std::path::PathBuf;

use solde_connector_banque_postale::{BanquePostale, manifest};
use solde_connector_sdk::browser::{ActionFailure, BrowserClient};
use solde_connector_sdk::http::{HttpClient, Method, RequestSummary};
use solde_connector_sdk::testkit::{
    Scripted, ScriptedBrowser, ScriptedInteraction, ScriptedRun, assert_ids_stable,
    assert_no_canary, assert_sends_nothing, assert_session_has_no_credentials,
    assert_twins_preserved, assert_unique_ids, block_on, canary_credentials, capture_logs,
    full_sync, interactive, live_browser, live_credentials, live_env, login_unattended, replay_env,
};
use solde_connector_sdk::{
    AccountKind, BankConnector, Challenge, ConnectorError, CredentialSet, InteractionError,
    NaiveDate, RemoteAccountId, SessionBlob, Tz,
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

const HOST: &str = "voscomptesenligne.labanquepostale.fr";
const SYNTHESIS_URL: &str = "https://voscomptesenligne.labanquepostale.fr/voscomptes/canalXHTML/comptesCommun/synthese_ccp/afficheSyntheseCCP-synthese_ccp.ea";
const LOGIN_URL: &str =
    "https://voscomptesenligne.labanquepostale.fr/auth/digital-authentification/connexion";
/// Where the bank lands once the login (and the approval) is done: out of the
/// login app, with a session marker on the page.
const CLIENT_URL: &str =
    "https://voscomptesenligne.labanquepostale.fr/voscomptes/particuliers/accueil";

const CHECKING_STATEMENT: &str = "/voscomptes/canalXHTML/CCP/releves_ccp/init-releve_ccp.ea";
const SAVINGS_STATEMENT: &str = "/voscomptes/canalXHTML/CNE/releveCNE/init-releve_cne.ea";
const SYNTHESIS_CHECKING: &str =
    "/voscomptes/canalXHTML/comptesCommun/synthese_ccp/afficheSyntheseCCP-synthese_ccp.ea";

/// One `.json` fixture directory.
fn fixture(dir: &str) -> PathBuf {
    fixtures().join(dir)
}

/// A connector replaying `dirs` over HTTP, with the given scripted browser.
fn connector_with(dirs: &[&str], browser: BrowserClient) -> (BanquePostale, HttpClient) {
    let paths: Vec<PathBuf> = dirs.iter().map(|dir| fixture(dir)).collect();
    let (env, http) = replay_env(&paths, day());
    (BanquePostale::new(env.with_browser(browser)), http)
}

fn credentials() -> CredentialSet {
    CredentialSet::new().with("username", "jane.doe")
}

/// A saved session, as the connector writes it: cookies and nothing else.
fn saved_session() -> SessionBlob {
    SessionBlob::new(
        br#"{"cookies":[{"name":"LBPSESSION","value":"CANARY-7f3a9c","domain":"voscomptesenligne.labanquepostale.fr","path":"/"}]}"#
            .to_vec(),
    )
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

fn done() -> ScriptedRun {
    ScriptedRun::Ok(vec![None])
}

fn timeout() -> ScriptedRun {
    ScriptedRun::Fail {
        op_index: 0,
        failure: ActionFailure::Timeout,
    }
}

/// The login-ok keypad, in on-screen order: the labels are shuffled per load.
const KEYPAD: [&str; 10] = ["2", "7", "0", "4", "9", "1", "8", "5", "3", "6"];

fn keypad_output() -> ScriptedRun {
    ScriptedRun::Ok(KEYPAD.iter().map(|key| Some((*key).to_owned())).collect())
}

/// The runs every browser login starts with: entry, identifier, keypad.
fn opening_runs() -> Vec<ScriptedRun> {
    vec![
        done(),          // goto the entry point
        done(),          // wait for the identifier field
        done(),          // fill the identifier
        done(),          // the Continuer button is visible
        done(),          // click it, which reveals the keypad
        done(),          // the keypad is visible
        keypad_output(), // its labels
    ]
}

/// A scripted browser whose page is `url`.
fn browser(runs: Vec<ScriptedRun>, url: &str) -> BrowserClient {
    ScriptedBrowser::new(runs, url, &[("LBPSESSION", "CANARY-7f3a9c", HOST)]).client()
}

/// The scripted browser itself, for a test that reads what the connector asked
/// of it (the session options, here).
fn browser_script(
    runs: Vec<ScriptedRun>,
    url: &str,
) -> (BrowserClient, std::sync::Arc<ScriptedBrowser>) {
    let script = ScriptedBrowser::new(runs, url, &[("LBPSESSION", "CANARY-7f3a9c", HOST)]);
    (script.client(), script)
}

/// The positions that type "123456" on [`KEYPAD`].
fn positions() -> Vec<u8> {
    // 1 -> index 5, 2 -> 0, 3 -> 8, 4 -> 3, 5 -> 7, 6 -> 9.
    vec![5, 0, 8, 3, 7, 9]
}

#[test]
fn full_replay() {
    let runs = {
        let mut runs = opening_runs();
        runs.push(ScriptedRun::Ok(vec![None; 6])); // the six keypad clicks
        runs.push(done()); // Se connecter
        runs
    };
    let (bank, http) = connector_with(&["login-ok"], browser(runs, SYNTHESIS_URL));
    let io = ScriptedInteraction::new(vec![Scripted::Positions(positions())]);
    let run = block_on(full_sync(
        &bank,
        &interactive(&io, credentials()),
        None,
        since(),
    ))
    .expect("sync succeeds");
    assert_eq!(
        io.challenges(),
        [Challenge::Keypad {
            label: "Tap your six-digit code on the La Banque Postale keypad".to_owned(),
            keys: KEYPAD.iter().map(|key| (*key).to_owned()).collect(),
            columns: 5,
        }]
    );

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
    assert_eq!(run.transactions[&account("00000000003")].len(), 1);

    assert_eq!(
        http.requests(),
        vec![
            req(Method::Get, SYNTHESIS_CHECKING),
            req(
                Method::Get,
                "/voscomptes/canalXHTML/comptesCommun/synthese_ep/afficheSyntheseEP-synthese_ep.ea"
            ),
            req(Method::Get, CHECKING_STATEMENT),
            req(Method::Get, CHECKING_STATEMENT),
            req(Method::Get, SAVINGS_STATEMENT),
            req(Method::Get, SAVINGS_STATEMENT),
        ],
        "the browser does the login; only data pages go over HTTP"
    );
    // The cards link to the checking menu and to the savings `frame` page
    // (measured live, 11 Dec 2026); only the coordinates are reused, so the
    // operations are always read from the `init` pages.
    assert!(
        http.requests()
            .iter()
            .all(|request| !request.path.contains("menuReleve")
                && !request.path.contains("frame-releve")),
        "{:?}",
        http.requests()
    );
}

#[test]
fn a_continu_button_reveals_the_keypad() {
    let runs = vec![
        done(),                         // goto
        done(),                         // wait for the identifier
        done(),                         // fill
        done(),                         // the Continuer button is visible
        done(),                         // click it
        done(),                         // the keypad becomes visible
        keypad_output(),                // its labels
        ScriptedRun::Ok(vec![None; 6]), // clicks
        done(),                         // Se connecter
    ];
    let (client, script) = browser_script(runs, SYNTHESIS_URL);
    let (bank, _) = connector_with(&["login-ok"], client);
    let io = ScriptedInteraction::new(vec![Scripted::Positions(positions())]);
    let outcome = block_on(bank.login(&interactive(&io, credentials()), None)).expect("login");
    // The bank announces no expiry: claiming one would surface as a consent
    // renewal notice for a consent that does not exist.
    assert_eq!(outcome.valid_until, None);

    // The identifier step is submitted before the keypad is read: the keypad
    // the page mounts behind it is hidden, and a hidden label is empty.
    let seen = script.actions();
    assert!(
        seen.iter().any(|action| action.op == "click"
            && action.selector.as_deref() == Some("#btnContinuer button")),
        "the Continuer button must be clicked"
    );

    // The keypad is addressed by its place among its buttons, never by DOM
    // child index: the bank's grid leaves empty cells, and a `nth-child` read
    // misses the tenth key there (measured live, 11 Dec 2026).
    let reads: Vec<&str> = seen
        .iter()
        .filter(|action| action.op == "text")
        .filter_map(|action| action.selector.as_deref())
        .collect();
    assert_eq!(reads.len(), 10, "{reads:?}");
    for (index, selector) in reads.iter().enumerate() {
        assert!(
            selector.ends_with(&format!("button:visible >> nth={index}")),
            "{selector}"
        );
        assert!(!selector.contains("nth-child"), "{selector}");
    }
    let keypad = "div[data-tb-cvd-id='password']";
    let clicks: Vec<String> = seen
        .iter()
        .filter(|action| action.op == "click")
        .filter_map(|action| action.selector.clone())
        .filter(|selector| selector.starts_with(keypad))
        .collect();
    let expected: Vec<String> = positions()
        .iter()
        .map(|position| format!("{keypad} button:visible >> nth={position}"))
        .collect();
    assert_eq!(clicks, expected);
}

#[test]
fn a_control_button_among_the_keys_is_skipped() {
    // The live keypad (11 Dec 2026) keeps a control button among the digits, so
    // the ten-button batch is not all digits; the connector then reads the keys
    // one by one and clicks each where it is, not at its rank among digits.
    let layout = ["1", "2", "3", "4", "5", "6", "7", "8", "9", "Effacer", "0"];
    let mut runs = vec![
        done(), // goto
        done(), // wait for the identifier
        done(), // fill
        done(), // the Continuer button is visible
        done(), // click it
        done(), // the keypad becomes visible
        ScriptedRun::Ok(
            layout[..10]
                .iter()
                .map(|key| Some((*key).to_owned()))
                .collect(),
        ),
    ];
    runs.extend(
        layout
            .iter()
            .map(|key| ScriptedRun::Ok(vec![Some((*key).to_owned())])),
    );
    runs.push(ScriptedRun::Fail {
        op_index: 0,
        failure: ActionFailure::NotFound,
    });
    runs.push(ScriptedRun::Ok(vec![None; 6])); // clicks
    runs.push(done()); // Se connecter

    let (client, script) = browser_script(runs, SYNTHESIS_URL);
    let (bank, _) = connector_with(&["login-ok"], client);
    let io = ScriptedInteraction::new(vec![Scripted::Positions(vec![0, 1, 2, 3, 4, 9])]);
    block_on(bank.login(&interactive(&io, credentials()), None)).expect("login");

    let challenges = io.challenges();
    assert_eq!(
        challenges[0],
        Challenge::Keypad {
            label: "Tap your six-digit code on the La Banque Postale keypad".to_owned(),
            keys: ["1", "2", "3", "4", "5", "6", "7", "8", "9", "0"]
                .iter()
                .map(|key| (*key).to_owned())
                .collect(),
            columns: 5,
        }
    );
    let keypad = "div[data-tb-cvd-id='password']";
    let clicks: Vec<String> = script
        .actions()
        .into_iter()
        .filter(|action| action.op == "click")
        .filter_map(|action| action.selector)
        .filter(|selector| selector.starts_with(keypad))
        .collect();
    let expected: Vec<String> = [0, 1, 2, 3, 4, 10]
        .iter()
        .map(|button| format!("{keypad} button:visible >> nth={button}"))
        .collect();
    assert_eq!(clicks, expected, "0 sits after the control button");
}

/// A checking synthesis page as the bank's script renders it: the card the
/// served shell lacks, with the statement link of the fixtures.
const RENDERED_SYNTHESIS: &str = r#"<ul><li><div class="account-resume2020 account-resume--ccp"><h3 class="title"><a href="https://voscomptesenligne.labanquepostale.fr/voscomptes/canalXHTML/CCP/releves_ccp/init-releve_ccp.ea?compte.numero=11111111-1111-1111-1111-111111111111&amp;typeRecherche=5"><span class="pseudo-h3">Compte Bancaire </span><span>N&deg;&nbsp;000&#8239;00000001</span></a></h3><p class="amount-euro"><span class="lib sr-only">Solde </span>- 1&#8239;234,56&#8239;&euro;</p></div></li></ul>"#;

#[test]
fn a_synthesis_the_scripts_fill_is_read_in_the_browser() {
    // The HTTP page is a shell without a card (the bank left its scripts to
    // fill it); the same URL rendered in the login browser carries the card,
    // and that DOM is what the connector parses.
    let mut runs = opening_runs();
    runs.push(ScriptedRun::Ok(vec![None; 6])); // the keypad clicks
    runs.push(done()); // Se connecter
    runs.push(done()); // goto the checking synthesis
    runs.push(done()); // its card appears
    runs.push(ScriptedRun::Ok(vec![Some(RENDERED_SYNTHESIS.to_owned())])); // the rendered page
    let (bank, _) = connector_with(
        &["login-ok", "cardless-synthesis"],
        browser(runs, SYNTHESIS_URL),
    );
    let io = ScriptedInteraction::new(vec![Scripted::Positions(positions())]);
    let run = block_on(full_sync(
        &bank,
        &interactive(&io, credentials()),
        None,
        since(),
    ))
    .expect("sync succeeds");
    // The checking account came from the rendered page, the two savings
    // accounts from the server-rendered one.
    assert_eq!(run.accounts.len(), 3);
    assert_eq!(run.accounts[0].remote_id, account("00000000001"));
}

#[test]
fn the_mobile_approval_is_requested_and_closes_by_itself() {
    let runs = {
        let mut runs = opening_runs();
        runs.push(ScriptedRun::Ok(vec![None; 6])); // clicks
        runs.push(done()); // Se connecter
        runs.push(done()); // the security notice
        runs.push(done()); // its Continuer click sends the push
        runs.push(done()); // the client area carries "Se déconnecter"
        runs
    };
    // The login stays inside /auth/ until the approval, then the bank lands on
    // the client area; that landing is what ends the wait, with no user answer.
    let (client, script) = browser_script(runs, LOGIN_URL);
    script.queue_urls(&[LOGIN_URL, CLIENT_URL]);
    let (bank, _) = connector_with(&["login-ok"], client);
    // The user taps the keypad, then never clicks in the app: the bank's
    // approval must end the login on its own.
    let io = ScriptedInteraction::new(vec![Scripted::Positions(positions()), Scripted::Wait]);
    block_on(bank.login(&interactive(&io, credentials()), None)).expect("login");
    let challenges = io.challenges();
    assert_eq!(challenges.len(), 2);
    assert!(matches!(challenges[0], Challenge::Keypad { .. }));
    assert_eq!(
        challenges[1],
        Challenge::AppValidation {
            label: "Confirm the login in the La Banque Postale app".to_owned()
        }
    );
}

#[test]
fn leaving_the_login_app_without_a_session_marker_is_not_enough() {
    // The approval lands on a page outside `/auth/`, but that page carries no
    // "Se déconnecter"/"Mon profil": the reference implementation does not call
    // that a session, and neither does this connector.
    let runs = {
        let mut runs = opening_runs();
        runs.push(ScriptedRun::Ok(vec![None; 6])); // clicks
        runs.push(done()); // Se connecter
        runs.push(done()); // the security notice
        runs.push(done()); // its Continuer click sends the push
        runs.push(timeout()); // no "Se déconnecter"
        runs.push(timeout()); // no "Mon profil"
        // Nothing more is scripted: the next poll has nothing to answer.
        runs
    };
    let (client, script) = browser_script(runs, LOGIN_URL);
    script.queue_urls(&[LOGIN_URL, CLIENT_URL]);
    let (bank, _) = connector_with(&["login-ok"], client);
    let io = ScriptedInteraction::new(vec![Scripted::Positions(positions()), Scripted::Wait]);
    let error = block_on(bank.login(&interactive(&io, credentials()), None))
        .map(|_| ())
        .expect_err("a page without a session marker is not a session");
    assert!(
        matches!(error, ConnectorError::Broken { .. }),
        "the login kept polling instead of succeeding: {error:?}"
    );
}

#[test]
fn the_login_session_declares_its_hosts() {
    let runs = vec![
        done(),                         // goto
        done(),                         // wait for the identifier
        done(),                         // fill
        done(),                         // the Continuer button is visible
        done(),                         // click it
        done(),                         // the keypad becomes visible
        keypad_output(),                // its labels
        ScriptedRun::Ok(vec![None; 6]), // clicks
        done(),                         // Se connecter
    ];
    let (client, script) = browser_script(runs, SYNTHESIS_URL);
    let (bank, _) = connector_with(&["login-ok"], client);
    let io = ScriptedInteraction::new(vec![Scripted::Positions(positions())]);
    block_on(bank.login(&interactive(&io, credentials()), None)).expect("login");
    let options = script.options();
    let network = options[0]
        .network
        .clone()
        .expect("the login must declare its hosts");
    assert_eq!(network.documents, ["labanquepostale.fr"]);
    assert_eq!(
        network.resources,
        ["labanquepostale.fr", "advanced-web-analytics.com"]
    );
    assert_eq!(network.auto_admit, ["cloudfront.net"]);
    assert_eq!(network.auto_admit_max, 3);
}

#[test]
fn a_refused_login_is_an_authentication_failure() {
    let runs = {
        let mut runs = opening_runs();
        runs.push(ScriptedRun::Ok(vec![None; 6]));
        runs.push(done());
        runs.push(timeout()); // the probe for a logged-in page
        runs
    };
    let (bank, _) = connector_with(
        &["login-ok"],
        browser(runs, &format!("{LOGIN_URL}/message/0x132120c8")),
    );
    let io = ScriptedInteraction::new(vec![Scripted::Positions(positions())]);
    let error = block_on(bank.login(&interactive(&io, credentials()), None))
        .map(|_| ())
        .expect_err("the bank refused the password");
    assert_eq!(error, ConnectorError::AuthFailed);
}

#[test]
fn a_refused_login_after_the_keypad_is_never_retried() {
    // A refusal the connector cannot name (any message code other than the two
    // it knows) ends the attempt: the code was already submitted, so a retry
    // would pose another keypad and send it again.
    let runs = {
        let mut runs = opening_runs();
        runs.push(ScriptedRun::Ok(vec![None; 6]));
        runs.push(done());
        runs
    };
    let (bank, _) = connector_with(
        &["login-ok"],
        browser(runs, &format!("{LOGIN_URL}/message/0x00000001")),
    );
    let io = ScriptedInteraction::new(vec![Scripted::Positions(positions())]);
    let error = block_on(bank.login(&interactive(&io, credentials()), None))
        .map(|_| ())
        .expect_err("the bank refused the login");
    assert_eq!(
        error,
        ConnectorError::ChallengeTimeout,
        "a post-submit refusal must not be retryable"
    );
}

#[test]
fn a_submit_that_times_out_is_never_retried() {
    // The six positions were clicked and the submit click expired: it may have
    // reached the bank, so the engine must not retry with another keypad even
    // though the helper reported a timeout.
    let runs = {
        let mut runs = opening_runs();
        runs.push(ScriptedRun::Ok(vec![None; 6])); // the keypad clicks
        runs.push(timeout()); // #btnConfirmer
        runs
    };
    let (bank, _) = connector_with(&["login-ok"], browser(runs, SYNTHESIS_URL));
    let io = ScriptedInteraction::new(vec![Scripted::Positions(positions())]);
    let error = block_on(bank.login(&interactive(&io, credentials()), None))
        .map(|_| ())
        .expect_err("the submit timed out");
    assert_eq!(
        error,
        ConnectorError::ChallengeTimeout,
        "a submit that may have been sent is not retried"
    );
}

#[test]
fn a_keypad_that_changed_is_broken() {
    let mut runs = opening_runs();
    runs.pop(); // the expected keypad
    runs.push(ScriptedRun::Ok(
        ["1", "2", "3", "4", "5", "6", "7", "8", "9", "1"]
            .iter()
            .map(|key| Some((*key).to_owned()))
            .collect(),
    ));
    let (bank, _) = connector_with(&["login-ok"], browser(runs, SYNTHESIS_URL));
    let io = ScriptedInteraction::new(vec![Scripted::Positions(positions())]);
    let error = block_on(bank.login(&interactive(&io, credentials()), None))
        .map(|_| ())
        .expect_err("a repeated digit is a format change");
    assert!(matches!(error, ConnectorError::Broken { .. }));
}

#[test]
fn a_keypad_answer_of_the_wrong_shape_is_broken() {
    let runs = opening_runs();
    let (bank, _) = connector_with(&["login-ok"], browser(runs, SYNTHESIS_URL));
    let io = ScriptedInteraction::new(vec![Scripted::Positions(vec![1, 2, 3])]);
    let error = block_on(bank.login(&interactive(&io, credentials()), None))
        .map(|_| ())
        .expect_err("three positions are not a code");
    assert!(matches!(error, ConnectorError::Broken { .. }));
}

#[test]
fn a_cancelled_keypad_challenge_cancels_the_login() {
    let (bank, _) = connector_with(&["login-ok"], browser(opening_runs(), SYNTHESIS_URL));
    let io = ScriptedInteraction::new(vec![Scripted::Fail(InteractionError::Cancelled)]);
    let error = block_on(bank.login(&interactive(&io, credentials()), None))
        .map(|_| ())
        .expect_err("the user cancelled");
    assert_eq!(error, ConnectorError::ChallengeCancelled);
}

#[test]
fn a_missing_browser_helper_is_a_local_setup_gap() {
    let (env, _) = replay_env(&[fixture("login-ok")], day());
    let bank = BanquePostale::new(env);
    let io = ScriptedInteraction::new(vec![Scripted::Positions(positions())]);
    let error = block_on(bank.login(&interactive(&io, credentials()), None))
        .map(|_| ())
        .expect_err("no browser");
    // A local setup gap is retried (and capped), never a broken connector: a
    // `Broken` here would offer to switch banks over a missing helper.
    assert!(matches!(error, ConnectorError::Network(_)), "{error:?}");
    assert_eq!(io.count(), 0, "nothing was asked");
}

#[test]
fn a_dead_session_is_reported() {
    let (env, http) = replay_env(&[fixture("login-ok"), fixture("expired")], day());
    let bank = BanquePostale::new(env);
    let error = block_on(bank.accounts(&saved_session())).expect_err("the session is dead");
    assert_eq!(error, ConnectorError::SessionExpired);
    assert_eq!(http.requests(), vec![req(Method::Get, SYNTHESIS_CHECKING)]);
}

#[test]
fn a_dead_session_that_lands_on_the_login_app_is_reported() {
    let (env, http) = replay_env(&[fixture("login-ok"), fixture("expired-app")], day());
    let bank = BanquePostale::new(env);
    let error = block_on(bank.accounts(&saved_session())).expect_err("the session is dead");
    assert_eq!(error, ConnectorError::SessionExpired);
    // The redirect target is the login app: it is never fetched as a page.
    assert_eq!(http.requests(), vec![req(Method::Get, SYNTHESIS_CHECKING)]);
}

#[test]
fn a_dead_session_that_renders_the_login_form_is_reported() {
    let (env, _) = replay_env(&[fixture("login-ok"), fixture("expired-form")], day());
    let bank = BanquePostale::new(env);
    let error = block_on(bank.accounts(&saved_session())).expect_err("the session is dead");
    assert_eq!(error, ConnectorError::SessionExpired);
}

#[test]
fn a_server_error_is_retried_once_then_reported() {
    let (env, http) = replay_env(&[fixture("login-ok"), fixture("server-error")], day());
    let bank = BanquePostale::new(env);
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
    let (env, _) = replay_env(&[fixture("login-ok"), fixture("savings-fallback")], day());
    let bank = BanquePostale::new(env);
    let session = saved_session();
    let (savings, logs) = capture_logs(|| {
        block_on(async {
            bank.accounts(&session).await.expect("accounts");
            bank.transactions(&session, &account("00000000002"), since())
                .await
        })
    });
    let savings = savings.expect("statements");
    assert_eq!(savings.len(), 2);
    assert_eq!(savings[0].label, "INTEREST PAYMENT");
    assert!(
        logs.contains("trying its frame page"),
        "the fallback must be visible in the log: {logs}"
    );
}

#[test]
fn an_explicit_empty_message_reads_as_no_transactions() {
    let (env, _) = replay_env(&[fixture("login-ok"), fixture("empty-history")], day());
    let bank = BanquePostale::new(env);
    let session = saved_session();
    block_on(bank.accounts(&session)).expect("accounts");
    let checking = block_on(bank.transactions(&session, &account("00000000001"), since()))
        .expect("statements");
    assert!(checking.is_empty());
}

#[test]
fn a_cardless_synthesis_is_never_an_empty_account_list() {
    let (env, _) = replay_env(&[fixture("login-ok"), fixture("cardless-synthesis")], day());
    let bank = BanquePostale::new(env);
    // The saved session has no browser handle: the shell is parsed as served,
    // and the log says so.
    let (result, logs) = capture_logs(|| block_on(bank.accounts(&saved_session())));
    let error = result.expect_err("a maintenance page");
    assert!(
        matches!(error, ConnectorError::Broken { .. }),
        "never a snapshot that reads as `closed`: {error:?}"
    );
    assert!(
        logs.contains(r#"source="http_without_card""#),
        "the HTTP-only shell is named as such: {logs}"
    );
}

#[test]
fn an_unknown_product_is_never_a_skipped_account() {
    let (env, _) = replay_env(&[fixture("login-ok"), fixture("unknown-product")], day());
    let bank = BanquePostale::new(env);
    let error = block_on(bank.accounts(&saved_session())).expect_err("Compte Titres");
    assert!(matches!(error, ConnectorError::Broken { .. }));
}

#[test]
fn an_unattended_login_without_a_session_sends_nothing() {
    let (env, http) = replay_env(&[fixture("login-ok")], day());
    let bank = BanquePostale::new(env);
    let report = block_on(login_unattended(&bank, &http, None));
    assert_eq!(
        report.result.as_ref().err().cloned(),
        Some(ConnectorError::ScaRequired)
    );
    assert_sends_nothing(&report);
}

#[test]
fn an_unattended_login_stops_when_the_session_is_dead() {
    let (env, http) = replay_env(&[fixture("login-ok"), fixture("expired")], day());
    let bank = BanquePostale::new(env);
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
    let (env, http) = replay_env(&[fixture("login-ok")], day());
    let bank = BanquePostale::new(env);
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
        let runs = {
            let mut runs = opening_runs();
            runs.push(ScriptedRun::Ok(vec![None; 6]));
            runs.push(done());
            runs
        };
        let (bank, _) = connector_with(&["login-ok"], browser(runs, SYNTHESIS_URL));
        let io = ScriptedInteraction::new(vec![Scripted::Positions(positions())]);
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
    let runs = {
        let mut runs = opening_runs();
        runs.push(ScriptedRun::Ok(vec![None; 6]));
        runs.push(done());
        runs
    };
    let (bank, _) = connector_with(&["login-ok"], browser(runs, SYNTHESIS_URL));
    let io = ScriptedInteraction::new(vec![Scripted::Positions(positions())]);
    let outcome = block_on(bank.login(&interactive(&io, credentials()), None)).expect("login");
    assert_session_has_no_credentials(&outcome.session, &manifest());

    // A login attempted with canary credentials: the identifier travels to the
    // browser, never into the session or the logs.
    let runs = {
        let mut runs = opening_runs();
        runs.push(ScriptedRun::Ok(vec![None; 6]));
        runs.push(done());
        runs
    };
    let (bank, _) = connector_with(&["login-ok"], browser(runs, SYNTHESIS_URL));
    let credentials = canary_credentials(&manifest());
    let (result, logs) = capture_logs(|| {
        let io = ScriptedInteraction::new(vec![Scripted::Positions(positions())]);
        let outcome = block_on(bank.login(&interactive(&io, credentials), None));
        // One data read, so the capture always holds the SDK's request lines.
        if let Ok(outcome) = &outcome {
            let _ = block_on(bank.accounts(&outcome.session));
        }
        outcome
    });
    let outcome = result.expect("the scripted login succeeds");
    assert_session_has_no_credentials(&outcome.session, &manifest());
    assert_no_canary(&logs, "logs");
}

#[test]
fn a_rejected_synthesis_logs_its_shape_without_account_data() {
    let (env, _) = replay_env(&[fixture("login-ok"), fixture("unknown-product")], day());
    let bank = BanquePostale::new(env);
    let (result, logs) = capture_logs(|| block_on(bank.accounts(&saved_session())));
    assert!(
        matches!(result, Err(ConnectorError::Broken { .. })),
        "an unknown product is a format change"
    );
    assert!(logs.contains("synthesis page rejected"), "{logs}");
    // Counts and class names only: the card's number and label stay out.
    assert!(logs.contains("synthesis page shape"), "{logs}");
    assert!(!logs.contains("00000000004"), "{logs}");
    assert_no_canary(&logs, "logs");
}

#[test]
fn every_read_is_logged_without_account_data() {
    let runs = {
        let mut runs = opening_runs();
        runs.push(ScriptedRun::Ok(vec![None; 6])); // the six keypad clicks
        runs.push(done()); // Se connecter
        runs
    };
    let (bank, _) = connector_with(&["login-ok"], browser(runs, SYNTHESIS_URL));
    let io = ScriptedInteraction::new(vec![Scripted::Positions(positions())]);
    let (result, logs) = capture_logs(|| {
        block_on(full_sync(
            &bank,
            &interactive(&io, credentials()),
            None,
            since(),
        ))
    });
    result.expect("sync succeeds");
    // Each step names itself, so a failed sync points at the page that broke.
    assert!(logs.contains("starting an interactive login"), "{logs}");
    assert!(logs.contains("synthesis read"), "{logs}");
    assert!(
        logs.contains(r#"source="http""#),
        "a synthesis the bank serves over HTTP is named as such: {logs}"
    );
    assert!(logs.contains("reading a statement"), "{logs}");
    assert!(logs.contains("statement page read"), "{logs}");
    assert!(logs.contains("statement read complete"), "{logs}");
    // Structural facts only: no account number, session UUID or cookie.
    assert!(!logs.contains("00000000001"), "{logs}");
    assert!(
        !logs.contains("11111111-1111-1111-1111-111111111111"),
        "{logs}"
    );
    assert_no_canary(&logs, "logs");
}

#[test]
fn a_render_timeout_is_retryable_and_never_a_format_change() {
    // The HTTP synthesis is a shell and the browser render times out: a slow
    // helper is a `Network` failure the engine retries, not a `Broken`
    // connector (which would be marked broken and offered a switch). The
    // failure is logged with the page it stopped on.
    let runs = {
        let mut runs = opening_runs();
        runs.push(ScriptedRun::Ok(vec![None; 6])); // the keypad clicks
        runs.push(done()); // Se connecter
        runs.push(timeout()); // goto the synthesis, in the browser
        runs
    };
    let (bank, _) = connector_with(
        &["login-ok", "cardless-synthesis"],
        browser(runs, SYNTHESIS_URL),
    );
    let io = ScriptedInteraction::new(vec![Scripted::Positions(positions())]);
    let (result, logs) = capture_logs(|| {
        block_on(async {
            let outcome = bank
                .login(&interactive(&io, credentials()), None)
                .await
                .expect("login");
            bank.accounts(&outcome.session).await
        })
    });
    assert!(
        matches!(result, Err(ConnectorError::Network(_))),
        "a render timeout is retried, never a format change: {result:?}"
    );
    assert!(logs.contains("browser render failed"), "{logs}");
    assert!(!logs.contains("synthesis page rejected"), "{logs}");
    // The shell's own shape is logged before the render, too.
    assert!(logs.contains("synthesis page shape"), "{logs}");
}

/// The checking statement rows of one fixture set, as a saved session reads
/// them (the syntheses and the statement pages over HTTP).
fn checking_rows(dirs: &[&str]) -> Vec<solde_connector_sdk::RemoteTransaction> {
    let paths: Vec<PathBuf> = dirs.iter().map(|dir| fixture(dir)).collect();
    let (env, _) = replay_env(&paths, day());
    let bank = BanquePostale::new(env);
    let session = saved_session();
    block_on(async {
        bank.accounts(&session).await.expect("accounts");
        bank.transactions(&session, &account("00000000001"), since())
            .await
            .expect("statements")
    })
}

#[test]
fn a_statement_beyond_the_page_cap_is_broken_not_truncated() {
    // Eleven pages, ten read: the oldest rows would be dropped on every sync,
    // so the snapshot is refused instead of silently cut.
    let (env, http) = replay_env(&[fixture("login-ok"), fixture("too-many-pages")], day());
    let bank = BanquePostale::new(env);
    let session = saved_session();
    block_on(bank.accounts(&session)).expect("accounts");
    let error = block_on(bank.transactions(&session, &account("00000000001"), since()))
        .expect_err("a page follows the cap");
    assert!(matches!(error, ConnectorError::Broken { .. }), "{error:?}");
    // The cap is a cap: the eleventh page is never fetched, so its fixture is
    // only the link target that proves a page is missing.
    assert_eq!(
        http.requests()
            .iter()
            .filter(|request| request.path == CHECKING_STATEMENT)
            .count(),
        10,
        "ten statement pages, never the eleventh"
    );
}

#[test]
fn a_relabelled_operation_keeps_its_id_across_syncs() {
    // The bank rewrites a label in place (`TRANSFER RENT OCTOBER` becomes
    // `TRANSFER RENT 10/2026`): the operation is the same, so every id must be.
    let before = checking_rows(&["login-ok"]);
    let after = checking_rows(&["login-ok", "relabel"]);
    let identity =
        |rows: &[solde_connector_sdk::RemoteTransaction]| -> Vec<(Option<String>, Option<u32>)> {
            rows.iter()
                .map(|row| (row.remote_id.clone(), row.occurrence_index))
                .collect()
        };
    assert_eq!(before.len(), after.len());
    assert_eq!(identity(&before), identity(&after));

    let rent = |rows: &[solde_connector_sdk::RemoteTransaction]| {
        rows.iter()
            .find(|row| row.booking_date == NaiveDate::from_ymd_opt(2026, 10, 14).expect("date"))
            .expect("the rent row")
            .label
            .clone()
    };
    assert_eq!(rent(&before), "TRANSFER RENT OCTOBER");
    assert_eq!(
        rent(&after),
        "TRANSFER RENT 10/2026",
        "only the label moved"
    );
}

/// Run against a real account, on your machine only:
/// `SOLDE_LIVE_USERNAME=... cargo test -p solde-connector-banque-postale -- --ignored live`.
/// The six-digit code is never stored: the test only starts the login and
/// leaves the keypad challenge to a human. Never commit credentials or raw
/// recordings; `testkit::record_env` writes outside the repository.
#[test]
#[ignore = "needs a real account, the browser helper and network"]
fn live_against_your_own_account() {
    let Some(credentials) = live_credentials(&manifest(), "SOLDE_LIVE") else {
        return;
    };
    let browser = match live_browser() {
        Some(browser) => browser,
        None => {
            println!("browser helper: SOLDE_BROWSER_HELPER_TOKEN is not set");
            return;
        }
    };
    let bank = BanquePostale::new(live_env(Tz::Europe__Paris).with_browser(browser));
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
