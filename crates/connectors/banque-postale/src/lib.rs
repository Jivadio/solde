// SPDX-License-Identifier: AGPL-3.0-or-later
//! La Banque Postale direct connector (`Experimental`).
//!
//! La Banque Postale publishes no API. This connector speaks the web client's
//! pages, measured in `docs/connectors/banque-postale/protocol.md`. The bank may
//! change any page at any time: every failure must be clean, never a hang, and
//! never a leak of a code, a cookie or account data.
//!
//! Login runs in the browser helper, because the bank's login page runs
//! anti-fraud scripts that set a device fingerprint no plain HTTP client can
//! reproduce. The connector opens the entry page, reads the shuffled keypad the
//! bank shows, and asks the connection owner to tap their digits. Only the
//! **clicked positions** travel back; the page's own script builds the submit.
//! A new device then approves in the bank's mobile app. No login step is ever
//! retried, and no fresh login runs in
//! [`InteractionMode::Unattended`](solde_connector_sdk::InteractionMode): a
//! scheduled sync only reuses the saved session.
//!
//! The bank's session is a cookie jar that dies after a few idle minutes
//! (§ 7). A scheduled sync therefore finds it expired in practice; the engine
//! reports [`ConnectorError::SessionExpired`] and the owner starts a sync
//! again.

mod data;
mod html;
mod protocol;
mod session;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use solde_connector_sdk::browser::{
    Action, ActionFailure, BrowserError, BrowserSession, NetworkPolicy, SessionOptions,
};
use solde_connector_sdk::http::{HttpClient, HttpRequest, HttpResponse, Url};
use solde_connector_sdk::timers::pause;
use solde_connector_sdk::{
    BankConnector, Capabilities, Challenge, ChallengeResponse, Clock, ConnectorEnv, ConnectorError,
    ConnectorManifest, CredentialField, LoginContext, LoginOutcome, NaiveDate, RemoteAccount,
    RemoteAccountId, RemoteTransaction, SessionBlob, Stability, async_trait,
};

use crate::data::ParsedAccount;
use crate::protocol::StatementRef;
use crate::session::Session;

/// Connector id.
pub const ID: &str = "banque-postale";

/// Redirect hops a data read may take before the chain is treated as a loop or
/// a hijack (§ 13).
const MAX_REDIRECTS: usize = 6;

/// Statement pages one account may read per sync (§ 13: cap the chain).
const MAX_PAGES: usize = 10;

/// The bank lays its keypad out in five columns of two.
const KEYPAD_COLUMNS: u32 = 5;
/// The code has six digits; the page accepts six clicked positions.
const KEYPAD_LENGTH: usize = 6;

/// The login page's controls, as measured (§ 2, § 4).
const USERNAME_SELECTOR: &str = "#identifiant";
const CONTINUE_SELECTOR: &str = "#btnContinuer button";
/// The same button, only when visible: the identifier step shows it, and
/// clicking a hidden one would wait for a page that will never show it.
const CONTINUE_VISIBLE: &str = "#btnContinuer button:visible";
/// The keypad's buttons, **when visible**. The live page (11 Dec 2026) mounts
/// the keypad hidden behind the identifier step: an attached but hidden button
/// has no readable label (`innerText` is empty) and cannot be clicked, so the
/// connector waits for a visible one, which is also what the owner taps.
const KEYPAD_SELECTOR: &str = "div[data-tb-cvd-id='password'] button:visible";
const SUBMIT_SELECTOR: &str = "#btnConfirmer";
/// The "reinforced authentication" notice. Its button sends the push (§ 4).
const NOTICE_SELECTOR: &str = "hj9-authentification-forte-information";
/// The approval screen shown after the notice.
const APPROVAL_SCREEN_SELECTOR: &str = "hj9-authentification-terminal-confiance";
/// Strong-auth screens this connector does not drive. Seeing one is a clean
/// failure with a generic reason, never a guessed flow.
const UNSUPPORTED_SCREEN_SELECTORS: &[&str] = &[
    "hj9-authentification-numero-securise",
    "hj9-authentification-certicode-plus",
    "hj9-authentification-cvd",
];
/// A logged-in page offers to sign out or to open the profile; the app keeps
/// its URL until it reaches the client area, and these are the markers the
/// reference implementation trusts there.
const LOGGED_IN_SELECTORS: &[&str] = &["text=Se déconnecter", "text=Mon profil"];
/// The operations table the statement pages render once their script ran.
const STATEMENT_TABLE_SELECTOR: &str = "#mouvementsTable";
/// The old login form marker, when the page re-renders after a refused login.
const LOGIN_FORM_SELECTOR: &str = "form[name=formAccesCompte]";

/// Two seconds between two browser polls: the bank's own page polls at three.
const POLL_INTERVAL: Duration = Duration::from_secs(2);
/// How long the first post-submit screen may take to appear.
const LOGIN_POLL_ATTEMPTS: usize = 15;
/// The mobile approval window, a little under three minutes (§ 4).
const APPROVAL_POLL_ATTEMPTS: usize = 75;

/// Hosts that may become the session's page: the bank's own, never another.
const DOCUMENT_HOSTS: &[&str] = &["labanquepostale.fr"];
/// What the login page may load: the bank itself and the analytics frame its
/// anti-fraud ships, which is where the mobile approval was observed (§ 4).
const RESOURCE_HOSTS: &[&str] = &["labanquepostale.fr", "advanced-web-analytics.com"];
/// The distributions the bank rotates its scripts through. A pinned hostname
/// goes stale within days, so a first-sight host under one of these suffixes
/// is admitted per session, up to [`CDN_HOST_LIMIT`].
const CDN_HOSTS: &[&str] = &["cloudfront.net"];
const CDN_HOST_LIMIT: u8 = 3;

/// How many buttons of the keypad container are read when the first ten are
/// not all digits: the bank's grid carries control buttons and empty cells.
const KEYPAD_SCAN_LIMIT: usize = 16;

/// A digit key, and the button of the keypad container it lives in.
///
/// The bank's grid leaves cells empty and may put a control button (the
/// validation key of a longer code, an "effacer" key) among the digits, so a
/// key's place among the digits is not its place among the buttons: clicks
/// address the button, the challenge carries the digit order.
struct KeypadKey {
    label: String,
    button: usize,
}

/// Whether a button's text is one ASCII digit, and nothing else.
fn is_key_digit(label: &str) -> bool {
    label.len() == 1 && label.as_bytes()[0].is_ascii_digit()
}

/// What one statement endpoint answered.
enum Read {
    Page(String),
    /// `404`: the savings `init` page, whose `frame` fallback stands in.
    Missing,
}

/// The `src` paths of up to eight `tag` elements, query dropped and
/// identifiers masked: a shell page names the assets or frames it loads.
fn sources(page: &str, tag: &str, attribute: &str) -> String {
    let mut found: Vec<String> = Vec::new();
    let open = format!("<{tag}");
    for (index, _) in page.match_indices(&open) {
        let Some(end) = page[index..].find('>') else {
            break;
        };
        let element = &page[index..index + end];
        let marker = format!("{attribute}=\"");
        let Some((_, rest)) = element.split_once(&marker) else {
            continue;
        };
        let Some((value, _)) = rest.split_once('"') else {
            continue;
        };
        if value.is_empty() {
            continue;
        }
        let path = value.split(['?', '#']).next().unwrap_or(value);
        if !path.starts_with('/') {
            continue;
        }
        let path = solde_connector_sdk::http::redact_path(path);
        if !found.contains(&path) && found.len() < 8 {
            found.push(path);
        }
    }
    found.join(",")
}

/// Logs what a synthesis page looked like, in counts and class names only.
///
/// A page with no card is either a format change, a retired page or a session
/// that landed somewhere else; these markers tell them apart without putting a
/// label, amount or account number in a log line. Class names are structural
/// (CSS-module and component names), never member data.
///
/// Kept at `debug`: the bank serves a cardless shell on every sync, so the
/// detail is only useful when diagnosing (`solde_connector_banque_postale=debug`);
/// the failure itself is logged at `warn` by the caller.
fn log_page_shape(endpoint: &str, page: &str) {
    let lower = page.to_lowercase();
    let mut classes: BTreeMap<&str, usize> = BTreeMap::new();
    for token in page
        .match_indices("class=\"")
        .filter_map(|(index, _)| page[index + 7..].split_once('"').map(|(value, _)| value))
        .flat_map(|value| value.split_whitespace())
    {
        if token.len() <= 48 {
            *classes.entry(token).or_default() += 1;
        }
    }
    let mut ranked: Vec<(&str, usize)> = classes.into_iter().collect();
    ranked.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
    let top = ranked
        .into_iter()
        .take(16)
        .map(|(name, count)| format!("{name}:{count}"))
        .collect::<Vec<_>>()
        .join(",");
    // The page's links, path only (query and fragment dropped, identifiers
    // masked): a portal page names the account pages it now serves.
    let mut links: Vec<String> = Vec::new();
    for (index, _) in page.match_indices("href=\"") {
        let Some((value, _)) = page[index + 6..].split_once('"') else {
            continue;
        };
        let path = value.split(['?', '#']).next().unwrap_or(value);
        if !path.starts_with('/') {
            continue;
        }
        let path = solde_connector_sdk::http::redact_path(path);
        if !links.contains(&path) && links.len() < 12 {
            links.push(path);
        }
    }
    tracing::debug!(
        endpoint,
        bytes = page.len(),
        cards = page.matches("account-resume").count(),
        tables = page.matches("<table").count(),
        forms = page.matches("<form").count(),
        scripts = page.matches("<script").count(),
        modules = page.matches("type=\"module\"").count(),
        iframes = page.matches("<iframe").count(),
        app_roots = page.matches("hj9-root").count() + page.matches("app-root").count(),
        compte = lower.matches("compte").count(),
        solde = lower.matches("solde").count(),
        logged_in = lower.matches("se déconnecter").count() + lower.matches("mon profil").count(),
        top_classes = top,
        top_links = links.join(","),
        script_sources = sources(page, "script", "src"),
        frame_sources = sources(page, "iframe", "src"),
        "synthesis page shape"
    );
}

/// What La Banque Postale needs from the user, and what it can fetch.
pub fn manifest() -> ConnectorManifest {
    ConnectorManifest {
        id: ID,
        display_name: "La Banque Postale",
        capabilities: Capabilities::none().with_accounts().with_transactions(),
        credential_fields: vec![CredentialField::text("username", "Customer identifier")],
        setup_flow: "banque-postale",
        // An undocumented, server-rendered web flow: the bank may change it at
        // any time. Every new direct connector starts here.
        stability: Stability::Experimental,
    }
}

pub struct BanquePostale {
    http: HttpClient,
    browser: Option<solde_connector_sdk::browser::BrowserClient>,
    clock: Clock,
    /// The account-number to statement-coordinates map of the last `accounts`
    /// read, so `transactions` does not re-read the synthesis pages. One
    /// connector instance lives for one sync.
    links: Mutex<BTreeMap<String, StatementRef>>,
    /// How many statement reads this instance has started, so a log line can
    /// say "read 2 of this sync" without naming the account. A retry of the
    /// same account gets its own number: it is a new read, not a new account.
    statement_reads: AtomicU32,
}

impl BanquePostale {
    /// A connector for one connection, using the HTTP client and (when the
    /// app provides one) the browser helper of `env`.
    pub fn new(env: ConnectorEnv) -> Self {
        Self {
            http: env.http,
            browser: env.browser,
            clock: env.clock,
            links: Mutex::new(BTreeMap::new()),
            statement_reads: AtomicU32::new(0),
        }
    }

    /// Adds the session cookies and the announced language to a request.
    fn decorate(&self, jar: &Session, request: HttpRequest) -> HttpRequest {
        let request = match jar.cookie_header(request.url()) {
            Some(cookies) => request.header("cookie", &cookies),
            None => request,
        };
        request.header("accept-language", protocol::LANGUAGE)
    }

    /// Sends a data request with the session cookies, keeping the cookies the
    /// bank sets.
    async fn send(
        &self,
        jar: &mut Session,
        request: HttpRequest,
    ) -> Result<HttpResponse, ConnectorError> {
        let url = request.url().clone();
        let response = self.http.send(self.decorate(jar, request)).await?;
        jar.absorb(response.header_all("set-cookie"), &url);
        Ok(response)
    }

    /// A read that may be retried once: a `5xx` or a dropped connection is the
    /// bank being briefly unavailable, never a protocol change (§ 7). A login
    /// step is never retried; only reads go through here.
    async fn send_retrying(
        &self,
        jar: &mut Session,
        url: &Url,
    ) -> Result<HttpResponse, ConnectorError> {
        match self.send(jar, HttpRequest::get(url.clone())).await {
            Ok(response) if is_server_error(response.status()) => {
                self.send(jar, HttpRequest::get(url.clone())).await
            }
            Err(ConnectorError::Network(_)) => self.send(jar, HttpRequest::get(url.clone())).await,
            other => other,
        }
    }

    /// Reads a data page, following its redirects. A redirect to the login
    /// form or the login app, or a rendered login form, means the session is
    /// dead (§ 7).
    async fn fetch(&self, jar: &mut Session, url: &Url) -> Result<Read, ConnectorError> {
        let mut current = url.clone();
        for _ in 0..MAX_REDIRECTS {
            // The new app answers `/auth/...` for a dead session (and for
            // every legacy page once it expires); its URL is never a read.
            if protocol::is_login_app(&current) {
                return Err(ConnectorError::SessionExpired);
            }
            let response = self.send_retrying(jar, &current).await?;
            let status = response.status();
            if is_redirect(status) {
                let location = redirect_target(&response)?;
                if location.path().contains("loginform") {
                    return Err(ConnectorError::SessionExpired);
                }
                current = location;
                continue;
            }
            return match status {
                200..=299 => {
                    let page = response.text()?.to_owned();
                    if data::is_login_form(&page) || data::is_login_app_shell(&page) {
                        Err(ConnectorError::SessionExpired)
                    } else {
                        Ok(Read::Page(page))
                    }
                }
                404 => Ok(Read::Missing),
                401 | 403 => Err(ConnectorError::SessionExpired),
                _ => Err(status_error("a data page", status)),
            };
        }
        Err(ConnectorError::broken("the bank redirects in a loop"))
    }

    /// A saved session. The bank announces no expiry (§ 7), so none is claimed: a
    /// made-up date would show up as a consent-renewal notice for a consent that
    /// does not exist, and the session probe already detects a dead jar.
    fn outcome(jar: Session) -> Result<LoginOutcome, ConnectorError> {
        Ok(LoginOutcome::new(jar.write()?))
    }

    /// Runs one browser batch, mapping the helper's errors.
    async fn act(
        session: &BrowserSession,
        actions: &[Action],
    ) -> Result<Vec<Option<String>>, ConnectorError> {
        session.run(actions).await.map_err(browser_error)
    }

    /// Whether `selector` is attached within `timeout`. A missing element is a
    /// "no", never an error; anything else fails the login.
    async fn present(
        session: &BrowserSession,
        selector: &str,
        timeout: Duration,
    ) -> Result<bool, ConnectorError> {
        match session.run(&[Action::wait_for(selector, timeout)]).await {
            Ok(_) => Ok(true),
            Err(BrowserError::Action {
                failure: ActionFailure::Timeout,
                ..
            }) => Ok(false),
            Err(error) => Err(browser_error(error)),
        }
    }

    /// One keypad button, by its place among the keypad's buttons.
    ///
    /// The bank's grid leaves empty cells (a placeholder between the last digit
    /// and `0`), so a position is not a DOM child index: `nth-child` misses the
    /// tenth button there. `>> nth=` addresses the list of matching buttons,
    /// which is what the reference implementation clicks.
    fn keypad_key(index: usize) -> String {
        format!("{KEYPAD_SELECTOR} >> nth={index}")
    }

    /// The login page's keypad, in on-screen order (§ 2). Exactly ten distinct
    /// ASCII digits, or a clean format failure.
    ///
    /// The ten buttons are read in one batch, which is all a keypad of ten keys
    /// needs. When one of them is not a digit — a control button or an empty
    /// cell sits among the keys on the live page — each button is read on its
    /// own, so the digit keys can be told apart from the controls and still be
    /// clicked where they are. The message names a count, never a key.
    async fn read_keypad(session: &BrowserSession) -> Result<Vec<KeypadKey>, ConnectorError> {
        let batch: Vec<Action> = (0..10)
            .map(|index| Action::text(&Self::keypad_key(index)))
            .collect();
        match session.run(&batch).await {
            Ok(outputs) => {
                let entries: Vec<(String, usize)> = outputs
                    .into_iter()
                    .enumerate()
                    .map(|(index, output)| (output.unwrap_or_default().trim().to_owned(), index))
                    .collect();
                // Ten digit labels: the batch is the whole keypad, duplicates
                // included, and the check below is the final word.
                if entries.iter().all(|(label, _)| is_key_digit(label)) {
                    return Self::select_keys(entries);
                }
            }
            Err(BrowserError::Action {
                failure: ActionFailure::NotFound,
                ..
            }) => {}
            Err(error) => return Err(browser_error(error)),
        }
        Self::scan_keypad(session).await
    }

    /// Reads the keypad one button at a time, up to [`KEYPAD_SCAN_LIMIT`].
    async fn scan_keypad(session: &BrowserSession) -> Result<Vec<KeypadKey>, ConnectorError> {
        let mut entries = Vec::new();
        for index in 0..KEYPAD_SCAN_LIMIT {
            match session.run(&[Action::text(&Self::keypad_key(index))]).await {
                Ok(outputs) => entries.push((
                    outputs
                        .into_iter()
                        .next()
                        .flatten()
                        .unwrap_or_default()
                        .trim()
                        .to_owned(),
                    index,
                )),
                // Past the last button: the keypad has no more.
                Err(BrowserError::Action {
                    failure: ActionFailure::NotFound,
                    ..
                }) => break,
                Err(error) => return Err(browser_error(error)),
            }
        }
        Self::select_keys(entries)
    }

    /// Keeps the digit keys of `entries`, in order, and insists on ten distinct
    /// ones. A control button is skipped; anything else is a format change.
    fn select_keys(
        entries: impl IntoIterator<Item = (String, usize)>,
    ) -> Result<Vec<KeypadKey>, ConnectorError> {
        let keys: Vec<KeypadKey> = entries
            .into_iter()
            .filter(|(label, _)| is_key_digit(label))
            .map(|(label, button)| KeypadKey { label, button })
            .collect();
        if keys.len() != 10 {
            return Err(ConnectorError::broken(format!(
                "the login keypad shows {} digit keys",
                keys.len()
            )));
        }
        let unique: BTreeSet<&str> = keys.iter().map(|key| key.label.as_str()).collect();
        if unique.len() != 10 {
            return Err(ConnectorError::broken("the login keypad repeats a digit"));
        }
        Ok(keys)
    }

    /// Opens the entry point, fills the identifier and reveals the keypad (§ 1,
    /// § 2). The page's own scripts set the anti-fraud fingerprint.
    async fn open_login_form(
        session: &BrowserSession,
        username: &str,
    ) -> Result<(), ConnectorError> {
        Self::act(session, &[Action::goto(&protocol::entry_url())]).await?;
        Self::act(
            session,
            &[Action::wait_for(USERNAME_SELECTOR, Duration::from_secs(45))],
        )
        .await?;
        Self::act(session, &[Action::fill_secret(USERNAME_SELECTOR, username)]).await?;
        // The identifier step's button reveals the keypad; some page versions
        // show the keypad directly, with no button to click. A visible button
        // is clicked, as the reference implementation does — the keypad the
        // page pre-renders before that click is not the one it arms.
        if Self::present(session, CONTINUE_VISIBLE, Duration::from_secs(2)).await? {
            let _ = Self::act(session, &[Action::click(CONTINUE_SELECTOR)]).await;
        }
        Self::present(session, KEYPAD_SELECTOR, Duration::from_secs(15)).await?;
        Ok(())
    }

    /// Clicks the positions the owner answered, then submits with the bank's
    /// own button. The page's script turns the clicks into the submitted
    /// password; the connector never writes it.
    async fn submit_keypad(
        session: &BrowserSession,
        keypad: &[KeypadKey],
        positions: &[u8],
    ) -> Result<(), ConnectorError> {
        if positions.len() != KEYPAD_LENGTH
            || positions
                .iter()
                .any(|position| usize::from(*position) >= keypad.len())
        {
            return Err(ConnectorError::broken(
                "the keypad answer is not six positions",
            ));
        }
        let clicks: Vec<Action> = positions
            .iter()
            .map(|position| {
                let key = &keypad[usize::from(*position)];
                Action::click(&Self::keypad_key(key.button))
            })
            .collect();
        Self::act(session, &clicks).await?;
        Self::act(session, &[Action::click(SUBMIT_SELECTOR)])
            .await
            .map(|_| ())
    }

    /// Classifies the page after the submit, clicks the security notice when
    /// the bank shows one, and waits for the mobile approval (§ 4).
    async fn await_login(
        &self,
        session: &BrowserSession,
        ctx: &LoginContext<'_>,
    ) -> Result<(), ConnectorError> {
        for _ in 0..LOGIN_POLL_ATTEMPTS {
            pause(POLL_INTERVAL).await;
            let state = session.state().await.map_err(browser_error)?;
            // An error page is classified first: the new app's message routes
            // may sit outside the login app, which the success rule below
            // accepts as the client area.
            if let Some(message) = bank_message(&state.url) {
                match message {
                    BankMessage::InvalidCredentials => return Err(ConnectorError::AuthFailed),
                    BankMessage::Refused => {
                        // The login attempt is over: the bank refused it without
                        // judging the credentials, and a retry would pose another
                        // keypad and submit the code again (§ 3). The owner
                        // starts again.
                        return Err(ConnectorError::ChallengeTimeout);
                    }
                    BankMessage::Notice => {
                        // The old notice page: its Continuer link sends the
                        // push, exactly like the SPA button below.
                        Self::act(session, &[Action::click("#back-link")]).await?;
                        return self.approve(session, ctx).await;
                    }
                }
            }
            // Success is proven, never assumed: the legacy synthesis URL, or a
            // page that has left the login app **and** shows a session marker
            // (the reference implementation's rule). Inside `/auth/`, markers
            // are not trusted: the app can render "Se déconnecter" while the
            // session is not established.
            if Self::session_ready(session, &state.url).await? {
                return Ok(());
            }
            // The notice comes first: its Continuer is what creates the
            // approval transaction and sends the push.
            if Self::present(session, NOTICE_SELECTOR, Duration::from_secs(1)).await? {
                // This click is what sends the push notification (§ 4).
                Self::act(
                    session,
                    &[Action::click(&format!("{NOTICE_SELECTOR} button"))],
                )
                .await?;
                return self.approve(session, ctx).await;
            }
            if Self::present(session, APPROVAL_SCREEN_SELECTOR, Duration::from_secs(1)).await? {
                return self.approve(session, ctx).await;
            }
            if Self::present(session, LOGIN_FORM_SELECTOR, Duration::from_secs(1)).await? {
                return Err(ConnectorError::AuthFailed);
            }
            for screen in UNSUPPORTED_SCREEN_SELECTORS {
                if Self::present(session, screen, Duration::from_secs(1)).await? {
                    return Err(ConnectorError::broken(
                        "the bank asks for a strong authentication this connector does not drive",
                    ));
                }
            }
        }
        // The page stayed on the login app for the whole window: the bank never
        // confirmed the sign-in. Not a `Network` failure — the engine retries
        // those, and a retry would pose another keypad to the owner; this one
        // is theirs to restart.
        Err(ConnectorError::ChallengeTimeout)
    }

    /// A failure once the keypad answer was submitted: nothing may look retryable.
    ///
    /// The engine retries `Network`; here a retry would open a fresh browser, show
    /// the owner another keypad, submit the code again and may send a new push
    /// against a bank that just refused. The owner restarts the login instead
    /// (`ChallengeTimeout`, exactly what the approval wait already returns).
    fn no_retry_after_keypad(error: ConnectorError) -> ConnectorError {
        match error {
            ConnectorError::Network(_) => ConnectorError::ChallengeTimeout,
            other => other,
        }
    }

    /// Whether the browser is past the login and on the member's session.
    ///
    /// A legacy synthesis URL is conclusive. Otherwise the page must have left
    /// `/auth/` **and** carry a session marker: a page that merely navigated
    /// away (an interstitial, a redirect hop, a WAF page) is not a session yet,
    /// and inside `/auth/` the app's markers prove nothing.
    async fn session_ready(session: &BrowserSession, url: &str) -> Result<bool, ConnectorError> {
        // Inside the login app nothing proves a session, even when a route
        // parameter names a synthesis.
        if in_login_app(url) {
            return Ok(false);
        }
        if is_synthesis(url) {
            return Ok(true);
        }
        for marker in LOGGED_IN_SELECTORS {
            if Self::present(session, marker, Duration::from_secs(1)).await? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Waits for the mobile approval, up to the bank's window (§ 4).
    async fn approve(
        &self,
        session: &BrowserSession,
        ctx: &LoginContext<'_>,
    ) -> Result<(), ConnectorError> {
        let challenge = Challenge::AppValidation {
            label: "Confirm the login in the La Banque Postale app".to_owned(),
        };
        match ctx
            .challenge_or_confirm(challenge, self.await_approval(session))
            .await?
        {
            // The bank reported the approval first: the dialog closes by itself.
            None => Ok(()),
            // The user says they approved: the bank is the authority, so poll
            // until it agrees.
            Some(ChallengeResponse::Validated) => self.await_approval(session).await,
            Some(_) => Err(ConnectorError::broken(
                "unexpected answer to the in-app confirmation",
            )),
        }
    }

    async fn await_approval(&self, session: &BrowserSession) -> Result<(), ConnectorError> {
        for _ in 0..APPROVAL_POLL_ATTEMPTS {
            pause(POLL_INTERVAL).await;
            let state = session.state().await.map_err(browser_error)?;
            // The same proof as after the keypad: the approval is done once the
            // browser is past `/auth/` with a session marker, exactly where
            // `await_login` would have called it a success.
            if Self::session_ready(session, &state.url).await? {
                return Ok(());
            }
            // The bank gives no explicit refusal signal: any message page while
            // the approval waits means "not approved" (§ 4).
            if bank_message(&state.url).is_some() {
                return Err(ConnectorError::ChallengeTimeout);
            }
        }
        Err(ConnectorError::ChallengeTimeout)
    }

    /// The whole interactive login: browser page, keypad challenge, mobile
    /// approval, then the cookie jar the data reads need.
    async fn browser_login(
        &self,
        ctx: &LoginContext<'_>,
        username: &str,
    ) -> Result<Session, ConnectorError> {
        let browser = self.browser.as_ref().ok_or_else(|| {
            // A local setup gap, not a broken connector: retried (and capped)
            // rather than offering to switch banks.
            ConnectorError::Network(
                "no browser helper available: the La Banque Postale login needs one".to_owned(),
            )
        })?;
        let options = SessionOptions {
            locale: "fr-FR".to_owned(),
            network: Some(NetworkPolicy {
                documents: DOCUMENT_HOSTS
                    .iter()
                    .map(|host| (*host).to_owned())
                    .collect(),
                resources: RESOURCE_HOSTS
                    .iter()
                    .map(|host| (*host).to_owned())
                    .collect(),
                auto_admit: CDN_HOSTS.iter().map(|host| (*host).to_owned()).collect(),
                auto_admit_max: CDN_HOST_LIMIT,
            }),
            ..SessionOptions::default()
        };
        // `with_session` cannot carry the borrowed context into its closure
        // (its future outlives the borrows), so the session is closed by hand.
        let session = browser
            .create_session(&options)
            .await
            .map_err(browser_error)?;
        let result = self.browser_login_in(&session, ctx, username).await;
        match result {
            // The session stays open: the bank renders its account pages with
            // script, and the reads below need this logged-in browser. The
            // helper closes it once idle.
            Ok(login) => Ok(login),
            Err(error) => {
                let _ = session.close().await;
                Err(error)
            }
        }
    }

    async fn browser_login_in(
        &self,
        session: &BrowserSession,
        ctx: &LoginContext<'_>,
        username: &str,
    ) -> Result<Session, ConnectorError> {
        Self::open_login_form(session, username).await?;
        let keypad = Self::read_keypad(session).await?;
        let answer = ctx
            .challenge(Challenge::Keypad {
                label: "Tap your six-digit code on the La Banque Postale keypad".to_owned(),
                keys: keypad.iter().map(|key| key.label.clone()).collect(),
                columns: KEYPAD_COLUMNS,
            })
            .await?;
        let positions = match answer {
            ChallengeResponse::Positions(positions) => positions,
            _ => {
                return Err(ConnectorError::broken(
                    "unexpected answer to the keypad challenge",
                ));
            }
        };
        // From the submit on, the code may have reached the bank: no failure
        // may be retryable, because the engine retries `Network` and a retry
        // would open a fresh browser, pose another keypad, submit the code
        // again and possibly send a new push (§ 3). The owner restarts instead.
        let submitted = async {
            Self::submit_keypad(session, &keypad, &positions).await?;
            self.await_login(session, ctx).await?;
            // Inside the same window: after the submit, even reading the
            // helper's state must not look retryable.
            session.state().await.map_err(browser_error)
        }
        .await;
        let state = submitted.map_err(Self::no_retry_after_keypad)?;
        // The bank serves its account pages as a script-filled shell: keep this
        // browser and let the reads render the pages in it. The cookies still
        // travel with the blob, for the probe and for a bank that serves HTML.
        Ok(Session::from_browser(&state.cookies).with_browser(session.id()))
    }

    /// Renders `url` in the session's browser and returns the page as its
    /// scripts left it.
    ///
    /// `marker` is what the scripts must add before the page is read (the
    /// account cards, the operations table); its absence is not an error, so a
    /// page that legitimately has none is still parsed and judged by the
    /// parser. The read is bounded by the helper's action timeout.
    async fn rendered_page(
        &self,
        handle: &str,
        url: &Url,
        marker: &str,
    ) -> Result<String, ConnectorError> {
        let browser = self.browser.as_ref().ok_or_else(|| {
            ConnectorError::broken(
                "no browser helper available: this session reads its pages in one",
            )
        })?;
        let session = browser.attach(handle).map_err(browser_error)?;
        // The bank's page never lets the document settle, so the navigation is
        // committed and the marker waited for separately.
        Self::act(&session, &[Action::goto_committed(url.as_str())]).await?;
        // The scripts fill the document after it loads; a page without the
        // marker is still returned below.
        let _ = session
            .run(&[Action::wait_for(marker, Duration::from_secs(20))])
            .await;
        let mut outputs = Self::act(&session, &[Action::html()]).await?;
        outputs
            .pop()
            .flatten()
            .ok_or_else(|| ConnectorError::broken("the browser returned no page"))
    }

    /// Reads every account card of both synthesis pages (§ 9).
    async fn read_accounts(&self, jar: &mut Session) -> Result<Vec<ParsedAccount>, ConnectorError> {
        let mut parsed = Vec::new();
        for endpoint in [protocol::SYNTHESIS_CHECKING, protocol::SYNTHESIS_SAVINGS] {
            let url = protocol::url(endpoint)?;
            // The HTTP page first: the bank used to render it. When it carries
            // no card the scripts have not run (the portal shell), so the same
            // URL is rendered in the login browser and that DOM is parsed.
            let (page, source) = match self.fetch(jar, &url).await? {
                Read::Page(page) if data::has_account_card(&page) => (page, "http"),
                Read::Page(page) => {
                    // The HTTP page is a shell: say what it carries (counts and
                    // class names only), so a portal change is diagnosable.
                    log_page_shape(endpoint, &page);
                    match jar.browser() {
                        // A render failure is reported as itself: an unreachable
                        // or slow browser is retried, and a broken page keeps
                        // its own reason instead of a shell's parse error.
                        Some(handle) => match self
                            .rendered_page(handle, &url, "div.account-resume2020")
                            .await
                        {
                            Ok(rendered) => (rendered, "browser"),
                            Err(error) => {
                                self.log_render_failure(handle, endpoint, &error).await;
                                return Err(error);
                            }
                        },
                        // A session taken over HTTP alone (no browser kept):
                        // parse the page it got and fail closed on it.
                        None => (page, "http_without_card"),
                    }
                }
                Read::Missing => {
                    tracing::warn!(endpoint, "synthesis page missing");
                    return Err(ConnectorError::broken("a synthesis page is missing"));
                }
            };
            match data::parse_synthesis(&page) {
                Ok(accounts) => {
                    tracing::info!(
                        endpoint,
                        source,
                        bytes = page.len(),
                        cards = accounts.len(),
                        "synthesis read"
                    );
                    parsed.extend(accounts);
                }
                Err(error) => {
                    // A shell was already logged before the render; a page with
                    // cards — served or rendered — still needs its shape.
                    if source != "http_without_card" {
                        log_page_shape(endpoint, &page);
                    }
                    // Counts and class names only: a failed page has to be
                    // diagnosable without putting a label, a number or a
                    // balance in a log line.
                    tracing::warn!(
                        endpoint,
                        source,
                        bytes = page.len(),
                        "synthesis page rejected"
                    );
                    return Err(error);
                }
            }
        }
        let mut seen = BTreeSet::new();
        for entry in &parsed {
            if !seen.insert(entry.account.remote_id.clone()) {
                return Err(ConnectorError::broken(
                    "two account cards share an account number",
                ));
            }
        }
        Ok(parsed)
    }

    /// Remembers this snapshot's statement links, replacing the previous one:
    /// a per-session UUID must never outlive the sync that read it.
    fn remember_links(&self, parsed: &[ParsedAccount]) {
        let links = parsed.iter().map(link_of).collect();
        match self.links.lock() {
            Ok(mut guard) => *guard = links,
            // A panic elsewhere must not poison the sync's snapshot.
            Err(poisoned) => *poisoned.into_inner() = links,
        }
    }

    /// Adds links read by the `transactions` fallback without dropping the
    /// ones `accounts` already cached.
    fn merge_links(&self, parsed: &[ParsedAccount]) {
        let mut links = match self.links.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        for entry in parsed {
            let (number, link) = link_of(entry);
            links.insert(number, link);
        }
    }

    fn cached_link(&self, account: &RemoteAccountId) -> Option<StatementRef> {
        let links = match self.links.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        links.get(account.as_str()).cloned()
    }

    /// The statement coordinates of `account`, read from the synthesis pages
    /// when `accounts` did not run on this instance.
    async fn link_for(
        &self,
        jar: &mut Session,
        account: &RemoteAccountId,
    ) -> Result<StatementRef, ConnectorError> {
        if let Some(link) = self.cached_link(account) {
            return Ok(link);
        }
        let parsed = self.read_accounts(jar).await?;
        self.merge_links(&parsed);
        parsed
            .into_iter()
            .find(|entry| entry.account.remote_id == *account)
            .map(|entry| link_of(&entry).1)
            .ok_or_else(|| ConnectorError::broken("the account is no longer listed"))
    }

    /// Why a browser render failed, in a form that names no data: the failure
    /// kind, and the page's final path when the helper still knows it. A page
    /// that stopped on the login app is named as such, never as a statement.
    async fn log_render_failure(&self, handle: &str, endpoint: &str, error: &ConnectorError) {
        let kind = match error {
            ConnectorError::Network(_) => "network",
            ConnectorError::Broken { .. } => "broken",
            ConnectorError::SessionExpired => "session_expired",
            _ => "other",
        };
        let page = match self.browser.as_ref().map(|browser| browser.attach(handle)) {
            Some(Ok(session)) => match session.state().await {
                Ok(state) => Url::parse(&state.url).ok().map(|url| {
                    // Path only: a session token may sit in the query.
                    let path = solde_connector_sdk::http::redact_path(url.path());
                    if protocol::is_login_app(&url) {
                        format!("login_app{path}")
                    } else {
                        path
                    }
                }),
                Err(_) => None,
            },
            _ => None,
        };
        tracing::warn!(
            endpoint,
            kind,
            page = page.as_deref().unwrap_or(""),
            "browser render failed"
        );
    }

    /// Reads one statement page, with the savings `frame` fallback (§ 8).
    async fn statement_page(
        &self,
        jar: &mut Session,
        url: &Url,
        savings: bool,
    ) -> Result<(String, Url), ConnectorError> {
        match self.fetch(jar, url).await? {
            Read::Page(page) => Ok((page, url.clone())),
            Read::Missing if savings && url.path() != protocol::SAVINGS_FRAME => {
                tracing::info!("savings statement answered 404; trying its frame page");
                let fallback = protocol::savings_frame(url)?;
                match self.fetch(jar, &fallback).await? {
                    Read::Page(page) => Ok((page, fallback)),
                    Read::Missing => Err(ConnectorError::broken(
                        "a savings statement page is missing",
                    )),
                }
            }
            Read::Missing => Err(ConnectorError::broken("a statement page is missing")),
        }
    }
}

#[async_trait]
impl BankConnector for BanquePostale {
    fn manifest(&self) -> ConnectorManifest {
        manifest()
    }

    async fn login(
        &self,
        ctx: &LoginContext<'_>,
        prev: Option<SessionBlob>,
    ) -> Result<LoginOutcome, ConnectorError> {
        let mut jar = prev
            .as_ref()
            .and_then(|blob| Session::read(blob).ok())
            .unwrap_or_default();
        // 1. Reuse the saved session when it still works: probe a data page
        //    (a read, never a push), over HTTP first and then rendered in the
        //    browser the login kept open. Unattended runs may make it.
        if !jar.is_empty() {
            let synthesis = protocol::url(protocol::SYNTHESIS_CHECKING)?;
            let mut usable = false;
            match self.fetch(&mut jar, &synthesis).await {
                Ok(Read::Page(page)) if data::has_account_card(&page) => usable = true,
                Ok(Read::Page(_)) => {
                    // HTTP served a shell: the scripts have not run, so render
                    // the same URL in the login browser and judge that DOM.
                    let rendered = match jar.browser() {
                        Some(handle) => self
                            .rendered_page(handle, &synthesis, "div.account-resume2020")
                            .await
                            .ok(),
                        None => None,
                    };
                    if let Some(rendered) = rendered {
                        usable = data::has_account_card(&rendered);
                        if !usable {
                            log_page_shape(protocol::SYNTHESIS_CHECKING, &rendered);
                        }
                    }
                }
                // Expired, or gone: a fresh login needs the user.
                Ok(Read::Missing) | Err(ConnectorError::SessionExpired) => {}
                Err(error) => return Err(error),
            }
            if usable {
                tracing::info!("saved session accepted");
                return Self::outcome(jar);
            }
            // The saved session's browser is still open in the helper: close it
            // before the fresh login opens another, or every re-login within
            // the helper's idle window would hold one of its slots with a bank
            // page in it.
            if let (Some(browser), Some(handle)) = (self.browser.as_ref(), jar.browser())
                && let Ok(stale) = browser.attach(handle)
            {
                let _ = stale.close().await;
            }
            tracing::info!("saved session unusable");
        }
        if ctx.is_unattended() {
            tracing::info!("a fresh login needs the connection owner");
            return Err(ConnectorError::ScaRequired);
        }
        let credentials = ctx.credentials_required()?;
        let username = credentials.expose_required("username")?;
        tracing::info!("starting an interactive login");
        let fresh = self.browser_login(ctx, username).await?;
        if fresh.is_empty() {
            return Err(ConnectorError::broken(
                "the browser login returned no session cookie",
            ));
        }
        Self::outcome(fresh)
    }

    async fn accounts(&self, s: &SessionBlob) -> Result<Vec<RemoteAccount>, ConnectorError> {
        let mut jar = Session::read(s)?;
        let parsed = self.read_accounts(&mut jar).await?;
        self.remember_links(&parsed);
        Ok(parsed.into_iter().map(|entry| entry.account).collect())
    }

    async fn transactions(
        &self,
        s: &SessionBlob,
        account: &RemoteAccountId,
        since: NaiveDate,
    ) -> Result<Vec<RemoteTransaction>, ConnectorError> {
        let mut jar = Session::read(s)?;
        let link = self.link_for(&mut jar, account).await?;
        // The card's own link is a menu or a `frame` page: the coordinates it
        // carries are rebuilt into the `init` page that renders the table (§ 9).
        let first = link.url()?;
        let read = self.statement_reads.fetch_add(1, Ordering::Relaxed) + 1;
        tracing::info!(read, savings = link.is_savings(), "reading a statement");
        let mut rows = Vec::new();
        let mut next = Some(first);
        let mut seen = BTreeSet::new();
        let mut pages = 0u32;
        for _ in 0..MAX_PAGES {
            let Some(url) = next.take() else {
                break;
            };
            if !seen.insert(url.as_str().to_owned()) {
                return Err(ConnectorError::broken("the statement pagination loops"));
            }
            let (http_page, http_url) = self
                .statement_page(&mut jar, &url, link.is_savings())
                .await?;
            // The server-rendered page first; when its scripts have not run
            // (no table, no explicit empty message) the same URL is rendered in
            // the login browser, with the savings frame as the last resort. A
            // render failure keeps its own reason (retryable when it is a
            // timeout) instead of becoming a shell's parse error.
            let (page, current, source) = if data::statement_rows(&http_page).is_ok() {
                (http_page, http_url, "http")
            } else {
                match jar.browser() {
                    Some(handle) => {
                        let rendered = match self
                            .rendered_page(handle, &url, STATEMENT_TABLE_SELECTOR)
                            .await
                        {
                            Ok(rendered) => rendered,
                            Err(error) => {
                                self.log_render_failure(handle, "statement", &error).await;
                                return Err(error);
                            }
                        };
                        if data::statement_rows(&rendered).is_ok() || !link.is_savings() {
                            (rendered, url.clone(), "browser")
                        } else {
                            let fallback = protocol::savings_frame(&url)?;
                            match self
                                .rendered_page(handle, &fallback, STATEMENT_TABLE_SELECTOR)
                                .await
                            {
                                Ok(rendered) => (rendered, fallback, "browser_frame"),
                                Err(error) => {
                                    self.log_render_failure(handle, "statement", &error).await;
                                    return Err(error);
                                }
                            }
                        }
                    }
                    None => (http_page, http_url, "http_without_table"),
                }
            };
            let page_rows = data::statement_rows(&page)?;
            pages += 1;
            tracing::info!(
                read,
                page = pages,
                source,
                rows = page_rows.len(),
                "statement page read"
            );
            rows.extend(page_rows);
            next = data::next_statement_page(&page, &current, &link);
        }
        // One line per read, so a statement that stops early is never a silent
        // truncation: `truncated` means the page cap cut a page that exists,
        // and `statement pagination not followed` (debug) names a dropped link.
        tracing::info!(
            read,
            pages,
            rows = rows.len(),
            truncated = next.is_some(),
            "statement read complete"
        );
        if next.is_some() {
            // A page still follows the cap: its rows are the oldest, and
            // returning the ten pages read would drop them on every sync. A
            // refused snapshot is safer than a silent cut.
            return Err(ConnectorError::broken(
                "the statement has more pages than the connector reads",
            ));
        }
        // Number every row the bank returned before dropping the ones older
        // than `since`: the ids of twins are ranked over complete booking days
        // (§ 10), and filtering first would shift the rank of the twins on the
        // boundary day between a full and a partial sync.
        // The label is not part of a row's identity: the bank rewrites one in
        // place, and a label-keyed id booked the same operation twice (§ 10).
        let rows = data::synthesize_statement_ids(rows, self.clock.last_complete_day());
        Ok(rows
            .into_iter()
            .filter(|row| row.booking_date >= since)
            .collect())
    }
}

/// A page reached after the login that the bank uses to report an outcome.
enum BankMessage {
    /// The identifier or the code was refused.
    InvalidCredentials,
    /// The "reinforced authentication" notice: its Continuer sends the push.
    Notice,
    /// Anything else: the bank refused the login without judging credentials.
    Refused,
}

/// The message page a URL points at, on the old `message.html?param=` page or
/// the SPA's `/message/<code>` route.
fn bank_message(url: &str) -> Option<BankMessage> {
    let parsed = Url::parse(url).ok()?;
    let path = parsed.path();
    let code = protocol::query_param(&parsed, "param").or_else(|| {
        if path.contains("/message/") {
            path.rsplit('/').next().map(str::to_owned)
        } else {
            None
        }
    })?;
    Some(match code.as_str() {
        "AuthentInfoAF" => BankMessage::Notice,
        "0x132120c8" => BankMessage::InvalidCredentials,
        _ => BankMessage::Refused,
    })
}

/// Whether a URL is one of the account syntheses.
///
/// Only the path counts: a login-app route may carry a `return` or `url`
/// parameter that names a synthesis, and that is not a session.
fn is_synthesis(url: &str) -> bool {
    Url::parse(url)
        .map(|parsed| {
            let path = parsed.path();
            path.contains("afficheSynthese")
                || path.contains("synthese_ccp")
                || path.contains("synthese_ep")
        })
        .unwrap_or(false)
}

/// Whether a page URL is still the login app. An unparsable URL counts as
/// still there: success must be proven, never assumed.
fn in_login_app(url: &str) -> bool {
    Url::parse(url)
        .map(|parsed| protocol::is_login_app(&parsed))
        .unwrap_or(true)
}

/// A helper failure: an unreachable or slow helper is transient, a page that
/// moved under us is not.
fn browser_error(error: BrowserError) -> ConnectorError {
    match error {
        BrowserError::Unavailable(message) => {
            ConnectorError::Network(format!("browser helper: {message}"))
        }
        // The helper restarted, or the browser idled out between the login and
        // the reads: the saved session is gone, and only the owner can log in
        // again. A `Broken` here would mark a healthy connector as broken (and
        // offer to switch banks) over a local helper restart.
        BrowserError::SessionNotFound => ConnectorError::SessionExpired,
        // A wait that expires is a slow page, not a format change: the engine
        // retries `Network`, while `Broken` would mark a healthy connector as
        // broken (and offer to switch banks) over one slow render.
        BrowserError::Action {
            failure: ActionFailure::Timeout,
            ..
        } => ConnectorError::Network("the browser helper timed out".to_owned()),
        // A token mismatch or a missing helper is a local configuration
        // problem. It is retried (the engine caps its attempts) rather than
        // marking the connector broken, which would offer to switch banks over
        // a local setup mistake.
        BrowserError::Unauthorized => ConnectorError::Network(
            "the browser helper refused the token; check SOLDE_BROWSER_HELPER_TOKEN".to_owned(),
        ),
        other => ConnectorError::broken(other.to_string()),
    }
}

/// The cache key and statement coordinates of one parsed account.
fn link_of(entry: &ParsedAccount) -> (String, StatementRef) {
    (entry.account.remote_id.to_string(), entry.statement.clone())
}

fn is_redirect(status: u16) -> bool {
    (300..400).contains(&status)
}

fn is_server_error(status: u16) -> bool {
    (500..600).contains(&status)
}

/// A `5xx` is the bank being briefly unavailable, not a protocol change: the
/// engine retries `Network`, while `Broken` stops the job and marks the
/// connector broken.
fn status_error(context: &str, status: u16) -> ConnectorError {
    if is_server_error(status) {
        ConnectorError::Network(format!("{context}: the bank answered {status}"))
    } else {
        ConnectorError::broken(format!("{context}: unexpected status {status}"))
    }
}

/// The `Location` of a redirect, resolved on the bank origin.
fn redirect_target(response: &HttpResponse) -> Result<Url, ConnectorError> {
    let location = response
        .header("location")
        .ok_or_else(|| ConnectorError::broken("a redirect has no location"))?;
    protocol::resolve(location)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_synthesis_url_is_recognized() {
        assert!(is_synthesis(
            "https://voscomptesenligne.labanquepostale.fr/voscomptes/canalXHTML/comptesCommun/synthese_ccp/afficheSyntheseCCP-synthese_ccp.ea"
        ));
        assert!(!is_synthesis(
            "https://voscomptesenligne.labanquepostale.fr/connexion"
        ));
    }

    #[test]
    fn the_login_app_is_told_apart_from_the_client_area() {
        let base = "https://voscomptesenligne.labanquepostale.fr";
        assert!(in_login_app(&format!(
            "{base}/auth/digital-authentification/connexion?origin=particuliers"
        )));
        assert!(in_login_app(&format!(
            "{base}/auth/digital-authentification/message/0x132120c8"
        )));
        assert!(!in_login_app(&format!(
            "{base}/voscomptes/canalXHTML/comptesCommun/synthese_ccp/afficheSyntheseCCP-synthese_ccp.ea"
        )));
        assert!(!in_login_app(&format!("{base}/voscomptes/synthese")));
        // An unparsable URL has not been shown to be the client area.
        assert!(in_login_app("not a url"));
    }

    #[test]
    fn a_helper_session_that_vanished_is_an_expired_session() {
        // A helper restart or an idle browser between the login and the reads
        // must not mark the connector broken: the owner logs in again.
        assert_eq!(
            browser_error(BrowserError::SessionNotFound),
            ConnectorError::SessionExpired
        );
        // A local configuration problem is retried and capped, never broken.
        assert!(matches!(
            browser_error(BrowserError::Unauthorized),
            ConnectorError::Network(_)
        ));
        // A real protocol mismatch still marks the connector broken.
        assert!(matches!(
            browser_error(BrowserError::Protocol("unexpected".to_owned())),
            ConnectorError::Broken { .. }
        ));
    }

    #[test]
    fn a_synthesis_named_in_a_parameter_is_not_a_session() {
        // The login app may carry the page to return to in its query: only the
        // path proves where the browser is.
        assert!(!is_synthesis(
            "https://b.invalid/auth/digital-authentification/connexion?url=%2Fvoscomptes%2FcanalXHTML%2FcomptesCommun%2Fsynthese_ccp%2FafficheSyntheseCCP-synthese_ccp.ea"
        ));
        assert!(is_synthesis(
            "https://b.invalid/voscomptes/canalXHTML/comptesCommun/synthese_ccp/afficheSyntheseCCP-synthese_ccp.ea?from=login"
        ));
    }

    #[test]
    fn the_message_pages_are_classified() {
        assert!(matches!(
            bank_message("https://b.invalid/wsost/OstBrokerWeb/message.html?param=0x132120c8"),
            Some(BankMessage::InvalidCredentials)
        ));
        assert!(matches!(
            bank_message("https://b.invalid/wsost/OstBrokerWeb/message.html?param=AuthentInfoAF"),
            Some(BankMessage::Notice)
        ));
        assert!(matches!(
            bank_message("https://b.invalid/auth/digital-authentification/message/0x132120c8"),
            Some(BankMessage::InvalidCredentials)
        ));
        assert!(matches!(
            bank_message("https://b.invalid/wsost/OstBrokerWeb/message.html?param=0x00000001"),
            Some(BankMessage::Refused)
        ));
        assert!(bank_message("https://b.invalid/connexion").is_none());
    }
}
