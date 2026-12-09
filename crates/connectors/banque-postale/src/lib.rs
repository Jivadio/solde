// SPDX-License-Identifier: AGPL-3.0-or-later
//! La Banque Postale direct connector (`Experimental`).
//!
//! La Banque Postale publishes no API. This connector speaks the web client's
//! server-rendered pages, measured in `docs/connectors/banque-postale/protocol.md`
//! and captured (anonymized) in `fixtures/`. The bank may change any page at
//! any time: every failure must be clean, never a hang, and never a leak of a
//! code, a cookie or account data.
//!
//! Login is the customer identifier plus a six-digit code typed on a shuffled
//! virtual keypad. The code is a stored credential: the connector reads the
//! keypad labels, maps the code to the clicked positions itself and submits
//! the positions; the only challenge it raises is the mobile-app approval on
//! an untrusted device. Because a wrong code can lock the bank account, the
//! authentication POST is never retried, and no login step runs in
//! [`InteractionMode::Unattended`](solde_connector_sdk::InteractionMode), where
//! only a saved session is reused.
//!
//! The bank's session is a cookie jar that dies after a few idle minutes
//! (§ 7). A scheduled sync therefore finds it expired in practice; the engine
//! reports [`ConnectorError::SessionExpired`] and the owner starts a sync
//! again.
//!
//! **Live validation is pending.** The flow below is the HTTP one the T2
//! fixtures model; the browser-driven variant of § 5 is not implemented yet,
//! and the bank's anti-fraud fingerprint may refuse a plain HTTP login. See
//! `docs/connectors/banque-postale/acceptance.md`.

mod data;
mod html;
mod protocol;
mod session;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;
use std::time::Duration;

use solde_connector_sdk::http::{HttpClient, HttpRequest, HttpResponse, Url};
use solde_connector_sdk::ids::synthesize_remote_ids;
use solde_connector_sdk::timers::pause;
use solde_connector_sdk::{
    BankConnector, Capabilities, Challenge, ChallengeResponse, Clock, ConnectorEnv, ConnectorError,
    ConnectorManifest, CredentialField, DateTime, LoginContext, LoginOutcome, NaiveDate,
    RemoteAccount, RemoteAccountId, RemoteTransaction, SessionBlob, Stability, async_trait,
};

use crate::data::ParsedAccount;
use crate::session::Session;

/// Connector id.
pub const ID: &str = "banque-postale";

/// A conservative validity window for the cookie session: the bank announces
/// no expiry and refuses an idle jar after a few minutes (§ 7).
const SESSION_SECONDS: i64 = 600;

/// Redirect hops a login step may take before the chain is treated as a loop
/// or a hijack (§ 13).
const MAX_REDIRECTS: usize = 6;

/// Statement pages one account may read per sync (§ 13: cap the chain).
const MAX_PAGES: usize = 10;

/// Approval polls, three seconds apart: a little under three minutes, as long
/// as the bank's own approval window (§ 4).
const POLL_ATTEMPTS: usize = 50;
const POLL_INTERVAL: Duration = Duration::from_secs(3);

/// What one statement endpoint answered.
enum Read {
    Page(String),
    /// `404`: the savings `init` page, whose `frame` fallback stands in.
    Missing,
}

/// The statement link of one account, for this sync only. It carries the
/// per-session account UUID, never persisted: the stable identity is the
/// displayed number (§ 9).
#[derive(Clone)]
struct AccountLink {
    url: Url,
    savings: bool,
}

/// What La Banque Postale needs from the user, and what it can fetch.
pub fn manifest() -> ConnectorManifest {
    ConnectorManifest {
        id: ID,
        display_name: "La Banque Postale",
        capabilities: Capabilities::none().with_accounts().with_transactions(),
        credential_fields: vec![
            CredentialField::text("username", "Customer identifier"),
            // The stored code is six digits, entered on the bank's shuffled
            // keypad at login; the app only collects it.
            CredentialField::digits("code", "Six-digit secret code", 6),
        ],
        setup_flow: solde_connector_sdk::GENERIC_FLOW,
        // An undocumented, server-rendered web flow: the bank may change it at
        // any time. Every new direct connector starts here.
        stability: Stability::Experimental,
    }
}

pub struct BanquePostale {
    http: HttpClient,
    clock: Clock,
    /// The account-number to statement-link map of the last `accounts` read,
    /// so `transactions` does not re-read the synthesis pages. One connector
    /// instance lives for one sync.
    links: Mutex<BTreeMap<String, AccountLink>>,
}

impl BanquePostale {
    /// A connector for one connection, using the HTTP client of `env`
    /// (replayed or scripted in tests).
    pub fn new(env: ConnectorEnv) -> Self {
        Self {
            http: env.http,
            clock: env.clock,
            links: Mutex::new(BTreeMap::new()),
        }
    }

    /// Adds the session cookies and the announced language to a request.
    fn decorate(&self, jar: &Session, request: HttpRequest) -> HttpRequest {
        let request = match jar.cookie_header() {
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
        let response = self.http.send(self.decorate(jar, request)).await?;
        jar.absorb(response.header_all("set-cookie"));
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

    /// Reads a data page, following its redirects. A redirect or a rendered
    /// login form means the session is dead (§ 7).
    async fn fetch(&self, jar: &mut Session, url: &Url) -> Result<Read, ConnectorError> {
        let mut current = url.clone();
        for _ in 0..MAX_REDIRECTS {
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
                    if data::is_login_form(&page) {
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

    /// Reads a page that is part of the login flow, following whatever
    /// redirects it answers. Login pages are not data reads: a login form here
    /// is a classification problem for the caller, not an expired session.
    async fn get_text(&self, jar: &mut Session, url: &Url) -> Result<String, ConnectorError> {
        let mut current = url.clone();
        for _ in 0..MAX_REDIRECTS {
            let response = self.send_retrying(jar, &current).await?;
            let status = response.status();
            if is_redirect(status) {
                current = redirect_target(&response)?;
                continue;
            }
            return match status {
                200..=299 => Ok(response.text()?.to_owned()),
                _ => Err(status_error("a login page", status)),
            };
        }
        Err(ConnectorError::broken("the bank redirects in a loop"))
    }

    /// The entry point: the only supported start, which sets the WAF/SSO
    /// cookies and redirects to the login form (§ 1). Returns the form page
    /// and its final URL (the `Referer` of the authentication POST).
    async fn entry(&self, jar: &mut Session) -> Result<(String, Url), ConnectorError> {
        let mut current = protocol::url(protocol::ENTRY)?;
        for _ in 0..MAX_REDIRECTS {
            let response = self.send(jar, HttpRequest::get(current.clone())).await?;
            let status = response.status();
            if is_redirect(status) {
                current = redirect_target(&response)?;
                continue;
            }
            return match status {
                200..=299 => Ok((response.text()?.to_owned(), current)),
                // A WAF/SSO block before any credential was sent is upstream,
                // never an authentication failure (§ 11).
                401 | 403 => Err(ConnectorError::Network(
                    "the entry point refused access".to_owned(),
                )),
                _ => Err(status_error("the entry point", status)),
            };
        }
        Err(ConnectorError::broken(
            "the entry point redirects in a loop",
        ))
    }

    /// The trusted-device landing after the authentication POST: it must be a
    /// synthesis page, never the login form or a maintenance page.
    async fn landing(&self, jar: &mut Session, start: &Url) -> Result<(), ConnectorError> {
        let page = self.get_text(jar, start).await?;
        if data::is_login_form(&page) {
            return Err(ConnectorError::AuthFailed);
        }
        if !data::has_account_card(&page) {
            return Err(ConnectorError::broken(
                "the session landing page lists no account",
            ));
        }
        Ok(())
    }

    /// Identifier and code, then whichever second factor this device needs.
    /// Every step that could make the bank send a push goes through `ctx`,
    /// which refuses it in Unattended mode.
    async fn full_login(
        &self,
        ctx: &LoginContext<'_>,
        jar: &mut Session,
    ) -> Result<(), ConnectorError> {
        let credentials = ctx.credentials_required()?;
        let username = credentials.expose_required("username")?;
        let code = credentials.expose_required("code")?;

        // 1. Entry point and login form (§ 1, § 2).
        let (form_page, form_url) = self.entry(jar).await?;
        let form = data::login_form(&form_page)?;
        // A malformed stored code can never authenticate: fail before the one
        // POST that must not be retried (§ 3).
        let password = form.positions(code).ok_or(ConnectorError::AuthFailed)?;

        // 2. One authentication POST (§ 3). Never retried: a wrong code can
        //    lock the bank account.
        let fields = form.fields(username, &password);
        let pairs: Vec<(&str, &str)> = fields
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        let request = self
            .decorate(jar, HttpRequest::post(form.action.clone()))
            .header("origin", protocol::ORIGIN)
            .header("referer", form_url.as_str())
            .form(&pairs);
        let response = ctx.send(&self.http, request).await?;
        jar.absorb(response.header_all("set-cookie"));
        self.classify_auth(ctx, jar, &response).await
    }

    /// Classifies the authentication answer on its status and `Location`
    /// before following anything (§ 3, § 11).
    async fn classify_auth(
        &self,
        ctx: &LoginContext<'_>,
        jar: &mut Session,
        response: &HttpResponse,
    ) -> Result<(), ConnectorError> {
        let status = response.status();
        match status {
            // The credentials were judged and refused.
            401 | 403 => return Err(ConnectorError::AuthFailed),
            200..=299 => {
                return if data::is_login_form(response.text()?) {
                    Err(ConnectorError::AuthFailed)
                } else {
                    Err(ConnectorError::broken(
                        "the login answer is neither a session nor a challenge",
                    ))
                };
            }
            300..=399 => {}
            _ => return Err(status_error("the login", status)),
        }
        let target = redirect_target(response)?;
        if target.path().ends_with("message.html") {
            let param = protocol::query_param(&target, "param").unwrap_or_default();
            // Read the page so the outcome is classified on what the bank
            // actually served, not on the parameter alone.
            let page = self.get_text(jar, &target).await?;
            return match param.as_str() {
                // The push-approval notice (§ 4).
                "AuthentInfoAF" => self.challenge(ctx, jar, &page).await,
                // The documented refusal parameter (§ 3).
                "0x132120c8" => Err(ConnectorError::AuthFailed),
                // Any other parameter: the bank refused the login without
                // judging the credentials (§ 11).
                _ => Err(ConnectorError::Network(
                    "the bank refused the login".to_owned(),
                )),
            };
        }
        if target.path().contains("identif.ea") {
            // Trusted device: the session is ready, no second factor (§ 3).
            return self.landing(jar, &target).await;
        }
        if target.path().contains("loginform") {
            // Untrusted device: the waiting page (or, on a variant, the
            // notice) starts the approval (§ 4).
            let page = self.get_text(jar, &target).await?;
            return self.challenge(ctx, jar, &page).await;
        }
        Err(ConnectorError::broken(
            "the login redirected to an unknown page",
        ))
    }

    /// The security notice (§ 4): click its `Continuer` target, which is what
    /// sends the one push notification, then wait for the approval.
    async fn challenge(
        &self,
        ctx: &LoginContext<'_>,
        jar: &mut Session,
        page: &str,
    ) -> Result<(), ConnectorError> {
        if let Some(continue_url) = data::continue_url(page) {
            let waiting = self.follow_sca(ctx, jar, &continue_url).await?;
            return self.approve(ctx, jar, &waiting).await;
        }
        if data::waiting_poll_url(page).is_some() {
            return self.approve(ctx, jar, page).await;
        }
        Err(ConnectorError::broken(
            "the security page has no approval target",
        ))
    }

    /// Sends the one request that triggers the push (marked `triggers_sca`, so
    /// an Unattended context refuses it before it leaves the machine), then
    /// follows its redirect to the waiting page.
    async fn follow_sca(
        &self,
        ctx: &LoginContext<'_>,
        jar: &mut Session,
        url: &Url,
    ) -> Result<String, ConnectorError> {
        let request = self
            .decorate(jar, HttpRequest::get(url.clone()))
            .triggers_sca();
        let mut response = ctx.send(&self.http, request).await?;
        jar.absorb(response.header_all("set-cookie"));
        for _ in 0..MAX_REDIRECTS {
            if !is_redirect(response.status()) {
                break;
            }
            let target = redirect_target(&response)?;
            response = ctx
                .send(&self.http, self.decorate(jar, HttpRequest::get(target)))
                .await?;
            jar.absorb(response.header_all("set-cookie"));
        }
        match response.status() {
            200..=299 => Ok(response.text()?.to_owned()),
            status => Err(status_error("the security page", status)),
        }
    }

    /// Waits for the mobile approval, up to the bank's window (§ 4).
    async fn approve(
        &self,
        ctx: &LoginContext<'_>,
        jar: &mut Session,
        waiting_page: &str,
    ) -> Result<(), ConnectorError> {
        let poll = data::waiting_poll_url(waiting_page)
            .ok_or_else(|| ConnectorError::broken("the approval page has no polling URL"))?;
        let challenge = Challenge::AppValidation {
            label: "Confirm the login in the La Banque Postale app".to_owned(),
        };
        match ctx
            .challenge_or_confirm(challenge, self.await_approval(jar, &poll))
            .await?
        {
            // The bank reported the approval first: the dialog closes by itself.
            None => Ok(()),
            // The user says they approved: the bank is the authority, so poll
            // until it agrees.
            Some(ChallengeResponse::Validated) => self.await_approval(jar, &poll).await,
            Some(_) => Err(ConnectorError::broken(
                "unexpected answer to the in-app confirmation",
            )),
        }
    }

    async fn await_approval(&self, jar: &mut Session, poll: &Url) -> Result<(), ConnectorError> {
        for _ in 0..POLL_ATTEMPTS {
            pause(POLL_INTERVAL).await;
            let response = self.send_retrying(jar, poll).await?;
            let status = response.status();
            if is_redirect(status) {
                let target = redirect_target(&response)?;
                // The bank gives no explicit refusal signal: any message page
                // during the wait means "not approved" (§ 4).
                if target.path().ends_with("message.html") {
                    let _ = self.get_text(jar, &target).await;
                    return Err(ConnectorError::ChallengeTimeout);
                }
                self.landing(jar, &target).await?;
                return Ok(());
            }
            match status {
                // Keep waiting: this is the bank saying "no answer yet".
                200..=299 => {}
                // The wait expired or the user declined.
                401 | 403 => return Err(ConnectorError::ChallengeTimeout),
                404 => {
                    return Err(ConnectorError::broken(
                        "the approval polling URL is missing",
                    ));
                }
                // A transient outage is worth another poll.
                500..=599 => {}
                other => {
                    return Err(ConnectorError::broken(format!(
                        "the approval poll answered {other}"
                    )));
                }
            }
        }
        Err(ConnectorError::ChallengeTimeout)
    }

    /// A saved session, with the expiry the connector announces (§ 7).
    fn outcome(&self, jar: Session) -> Result<LoginOutcome, ConnectorError> {
        let valid_until =
            DateTime::from_timestamp(self.clock.now().timestamp() + SESSION_SECONDS, 0)
                .ok_or_else(|| ConnectorError::broken("cannot compute the session expiry"))?;
        Ok(LoginOutcome::new(jar.write()?).with_valid_until(valid_until))
    }

    /// Reads every account card of both synthesis pages (§ 9).
    async fn read_accounts(&self, jar: &mut Session) -> Result<Vec<ParsedAccount>, ConnectorError> {
        let mut parsed = Vec::new();
        for endpoint in [protocol::SYNTHESIS_CHECKING, protocol::SYNTHESIS_SAVINGS] {
            let url = protocol::url(endpoint)?;
            let page = match self.fetch(jar, &url).await? {
                Read::Page(page) => page,
                Read::Missing => {
                    return Err(ConnectorError::broken("a synthesis page is missing"));
                }
            };
            parsed.extend(data::parse_synthesis(&page)?);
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

    fn cached_link(&self, account: &RemoteAccountId) -> Option<AccountLink> {
        let links = match self.links.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        links.get(account.as_str()).cloned()
    }

    /// The statement link of `account`, read from the synthesis pages when
    /// `accounts` did not run on this instance.
    async fn link_for(
        &self,
        jar: &mut Session,
        account: &RemoteAccountId,
    ) -> Result<AccountLink, ConnectorError> {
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
        // 1. Reuse the saved session when it still works: the probe is a data
        //    read, so it never sends a push, and Unattended runs may make it.
        if !jar.is_empty() {
            let synthesis = protocol::url(protocol::SYNTHESIS_CHECKING)?;
            match self.fetch(&mut jar, &synthesis).await {
                Ok(Read::Page(page)) => {
                    if !data::has_account_card(&page) {
                        return Err(ConnectorError::broken(
                            "the synthesis page lists no account",
                        ));
                    }
                    return self.outcome(jar);
                }
                Ok(Read::Missing) => {
                    return Err(ConnectorError::broken(
                        "the checking synthesis page is missing",
                    ));
                }
                // 2. Expired: a fresh login needs the user. Stop before
                //    sending anything that could ask for a code.
                Err(ConnectorError::SessionExpired) => {}
                Err(error) => return Err(error),
            }
        }
        if ctx.is_unattended() {
            return Err(ConnectorError::ScaRequired);
        }
        self.full_login(ctx, &mut jar).await?;
        self.outcome(jar)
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
        let mut rows = Vec::new();
        let mut next = Some(link.url);
        let mut seen = BTreeSet::new();
        for _ in 0..MAX_PAGES {
            let Some(url) = next.take() else {
                break;
            };
            if !seen.insert(url.as_str().to_owned()) {
                return Err(ConnectorError::broken("the statement pagination loops"));
            }
            let (page, current) = self.statement_page(&mut jar, &url, link.savings).await?;
            rows.extend(data::statement_rows(&page)?);
            next = data::next_statement_page(&page, &current);
        }
        rows.retain(|row| row.booking_date >= since);
        // The bank gives no row id: the SDK synthesizes stable ids over
        // complete booking days (§ 10), keeping legitimate twins apart.
        Ok(synthesize_remote_ids(rows, self.clock.last_complete_day()))
    }
}

/// The cache key and statement link of one parsed account.
fn link_of(entry: &ParsedAccount) -> (String, AccountLink) {
    (
        entry.account.remote_id.to_string(),
        AccountLink {
            url: entry.statement.clone(),
            savings: protocol::is_savings_statement(&entry.statement),
        },
    )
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
