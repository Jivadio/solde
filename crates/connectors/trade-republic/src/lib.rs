// SPDX-License-Identifier: AGPL-3.0-or-later
//! Trade Republic direct connector (`Experimental`).
//!
//! Trade Republic publishes no API. This connector speaks the web app's
//! private protocol, measured by the S1 spike (`docs/spikes/S1-trade-republic.md`,
//! protocol notes in `docs/connectors/trade-republic/protocol.md`). The bank
//! may change it at any time: every failure must be clean, never a hang, and
//! never a leak of cookies, codes or account data.
//!
//! Login is phone number + PIN, then whichever second factor the account uses
//! (in-app confirmation or an authenticator code). Trade Republic does not
//! announce a session lifetime; measured, a saved session stops working after
//! about a day. The saved session is sealed by the sync engine and refreshed
//! without any user interaction; when the refresh is refused, an Unattended
//! sync stops with [`ConnectorError::ScaRequired`] and the owner starts a sync
//! again.
//!
//! The phone number and PIN are the connection's credentials: the sync engine
//! seals them (AES-256-GCM, `credentials` AAD domain) and opens them only for
//! an interactive login the owner starts. They never enter the session blob,
//! the logs or the fixtures.
//!
//! One login has two accounts, as the spike describes the bank: a cash account
//! (the transaction timeline, and the balance the `cash` topic reports) and a
//! securities account (the holdings, valued by `ticker` quotes).

mod data;
mod protocol;
mod session;
mod ws;

use std::collections::BTreeMap;
use std::sync::Mutex;

use serde_json::json;
use solde_connector_sdk::http::{HttpClient, HttpRequest, HttpResponse};
use solde_connector_sdk::ids::synthesize_remote_ids;
use solde_connector_sdk::timers::pause;
use solde_connector_sdk::ws::WsClient;
use solde_connector_sdk::{
    AccountKind, BankConnector, Capabilities, Challenge, ChallengeResponse, Clock, ConnectorEnv,
    ConnectorError, ConnectorManifest, CredentialField, CredentialKind, Currency, LoginContext,
    LoginOutcome, NaiveDate, RemoteAccount, RemoteAccountId, RemotePosition, RemoteQuote,
    RemoteTransaction, SessionBlob, Stability, async_trait,
};

use crate::session::Session;
use crate::ws::{Update, WsSession};

/// Connector id.
pub const ID: &str = "trade-republic";

/// The prefix of the cash account's remote id. What follows is the bank's own
/// `cashAccountNumber`, so the id is stable for one login and never shared
/// between two logins (a member may add a second Trade Republic account).
const CASH_ID_PREFIX: &str = "cash:";

const CASH_ACCOUNT_NAME: &str = "TR Cash";

/// The locale the connector announces. The bank treats it as display
/// preference, not as data: labels are returned in the account's own language.
const LOCALE: &str = "en";

/// How long the connector waits for the bank to register a confirmation made
/// in the Trade Republic app: reads two seconds apart, for the five minutes a
/// challenge stays open. The bank's own countdown ends the process sooner, and
/// an expired process stops the polling at once.
const CONFIRMATION_ATTEMPTS: usize = 150;
const CONFIRMATION_INTERVAL: std::time::Duration = std::time::Duration::from_secs(2);

/// What Trade Republic needs from the user, and what it can fetch.
pub fn manifest() -> ConnectorManifest {
    ConnectorManifest {
        id: ID,
        display_name: "Trade Republic",
        capabilities: Capabilities::none()
            .with_accounts()
            .with_transactions()
            .with_positions()
            .with_quotes(),
        credential_fields: vec![
            CredentialField {
                name: "phone",
                label: "Phone number",
                kind: CredentialKind::Text,
            },
            CredentialField {
                name: "pin",
                label: "PIN",
                kind: CredentialKind::Secret,
            },
        ],
        // A private, undocumented protocol: the bank may change it at any
        // time. Every new direct connector starts here.
        stability: Stability::Experimental,
    }
}

pub struct TradeRepublic {
    http: HttpClient,
    ws: Option<WsClient>,
    clock: Clock,
    /// The last portfolio fetched for an account, so `positions` and `quotes`
    /// in one sync do not fetch it twice. One connector instance lives for one
    /// sync, so an entry never outlives the run that read it.
    portfolios: Mutex<BTreeMap<String, Vec<RemotePosition>>>,
}

impl TradeRepublic {
    /// A connector for one connection, using the HTTP and WebSocket clients of
    /// `env` (replayed or scripted in tests).
    pub fn new(env: ConnectorEnv) -> Self {
        Self {
            http: env.http,
            ws: env.ws,
            clock: env.clock,
            portfolios: Mutex::new(BTreeMap::new()),
        }
    }

    fn cached_portfolio(&self, account: &str) -> Option<Vec<RemotePosition>> {
        let portfolios = match self.portfolios.lock() {
            Ok(portfolios) => portfolios,
            // A panic elsewhere must not lose the sync's snapshot.
            Err(poisoned) => poisoned.into_inner(),
        };
        portfolios.get(account).cloned()
    }

    fn remember_portfolio(&self, account: &str, positions: &[RemotePosition]) {
        let mut portfolios = match self.portfolios.lock() {
            Ok(portfolios) => portfolios,
            Err(poisoned) => poisoned.into_inner(),
        };
        portfolios.insert(account.to_owned(), positions.to_vec());
    }

    /// Sends with the session cookies, keeping the cookies the bank sets.
    async fn send(
        &self,
        jar: &mut Session,
        request: HttpRequest,
    ) -> Result<HttpResponse, ConnectorError> {
        let request = self
            .with_cookies(jar, request)
            .header("user-agent", protocol::USER_AGENT);
        let response = self.http.send(request).await?;
        jar.absorb(response.header_all("set-cookie"));
        Ok(response)
    }

    fn with_cookies(&self, jar: &Session, request: HttpRequest) -> HttpRequest {
        match jar.cookie_header() {
            Some(cookies) => request.header("cookie", &cookies),
            None => request,
        }
    }

    fn login_headers(&self, request: HttpRequest, device: &str) -> HttpRequest {
        request
            .header("accept-language", LOCALE)
            .header("x-tr-device-info", device)
            .header("x-tr-app-version", protocol::APP_VERSION)
            .header("x-tr-platform", protocol::PLATFORM)
    }

    /// Headers for a call that does not start a login (a session refresh).
    fn base_headers(&self, request: HttpRequest) -> HttpRequest {
        request
            .header("accept-language", LOCALE)
            .header("x-tr-app-version", protocol::APP_VERSION)
            .header("x-tr-platform", protocol::PLATFORM)
    }

    /// Refreshes the session the way the current frontend does. Without a
    /// refresh token (or its subject), the older endpoint stands in. Neither
    /// call triggers a 2FA.
    async fn refresh(&self, jar: &mut Session) -> Result<u16, ConnectorError> {
        // A session created before this connector kept a device id has none:
        // it refreshes without the header rather than inventing one.
        let device = jar
            .device_id()
            .map(|id| protocol::device_info(&self.clock, LOCALE, id));
        if jar.cookie("tr_refresh").is_some()
            && let Some(subject) = jar.subject()
        {
            let url = protocol::api_url("/api/v2/auth/web/session")?;
            let request = HttpRequest::post(url).json(&json!({ "subjectId": subject }))?;
            let request = match device {
                Some(device) => self.login_headers(request, &device),
                None => self.base_headers(request),
            };
            return Ok(self.send(jar, request).await?.status());
        }
        let url = protocol::api_url("/api/v1/auth/web/session")?;
        let request = HttpRequest::get(url);
        let request = match device {
            Some(device) => self.login_headers(request, &device),
            None => self.base_headers(request),
        };
        Ok(self.send(jar, request).await?.status())
    }

    /// Phone number and PIN, then whichever second factor the account uses.
    /// Every call that can make the bank send or ask for a code goes through
    /// `ctx`, which refuses it in Unattended mode.
    async fn full_login(
        &self,
        ctx: &LoginContext<'_>,
        jar: &mut Session,
    ) -> Result<(), ConnectorError> {
        let credentials = ctx.credentials_required()?;
        let phone = credentials.expose_required("phone")?;
        let pin = credentials.expose_required("pin")?;
        // One device id per connection, kept in its session: stable across its
        // refreshes and re-logins, never linked to the login or the host.
        let device_id = jar
            .device_id()
            .map(str::to_owned)
            .unwrap_or_else(protocol::random_device_id);
        jar.remember_device(&device_id);
        let device = protocol::device_info(&self.clock, LOCALE, &device_id);
        let url = protocol::api_url("/api/v2/auth/web/login")?;
        let request = self
            .with_cookies(jar, self.login_headers(HttpRequest::post(url), &device))
            .header("user-agent", protocol::USER_AGENT)
            .json(&json!({ "phoneNumber": phone, "pin": pin }))?
            .triggers_sca();
        let response = ctx.send(&self.http, request).await?;
        jar.absorb(response.header_all("set-cookie"));
        let status = response.status();
        // A refusal may arrive with a non-2xx status and an `errors` body, so
        // read the code before deciding on the status.
        let start: Option<protocol::LoginStart> = response.json().ok();
        // A 5xx is the bank being briefly unavailable, never a protocol change.
        if (500..=599).contains(&status) {
            return Err(unexpected_status("login", status));
        }
        if let Some(code) = start.as_ref().and_then(protocol::LoginStart::refusal) {
            return Err(refusal_error(code));
        }
        match status {
            200 | 201 => {}
            401 | 403 => return Err(ConnectorError::AuthFailed),
            429 => return Err(ConnectorError::RateLimited { retry_after: None }),
            other => return Err(unexpected_status("login", other)),
        }
        let process_id = start
            .and_then(|start| start.process_id)
            .ok_or_else(|| ConnectorError::broken("the login answer carries no process id"))?;

        // One read: it says which second factor this account uses.
        let process = self.login_process(jar, &process_id, &device).await?;
        let mut confirmed_elsewhere = false;
        if process.needs_authenticator() {
            let answer = ctx
                .challenge(Challenge::Otp {
                    label: "Authenticator code for Trade Republic".to_owned(),
                })
                .await?;
            let ChallengeResponse::Code(code) = answer else {
                return Err(ConnectorError::broken(
                    "unexpected answer to an authenticator challenge",
                ));
            };
            let path = format!(
                "{}/authenticator-verification",
                protocol::login_process_path(&process_id)?
            );
            let url = protocol::api_url(&path)?;
            let request = self
                .with_cookies(jar, self.login_headers(HttpRequest::post(url), &device))
                .header("user-agent", protocol::USER_AGENT)
                .json(&json!({ "code": code.expose() }))?
                .triggers_sca();
            let response = ctx.send(&self.http, request).await?;
            jar.absorb(response.header_all("set-cookie"));
            if !response.is_success() {
                return Err(ConnectorError::OtpRejected);
            }
        } else {
            // The user approves in the Trade Republic app. The connector also
            // watches the login process, so the dialog closes by itself once
            // the bank reports the confirmation; the user's own click still
            // wins when they make it.
            let confirmed = async {
                for _ in 0..CONFIRMATION_ATTEMPTS {
                    pause(CONFIRMATION_INTERVAL).await;
                    match self.login_process(jar, &process_id, &device).await {
                        Ok(process) if process.is_confirmed() => return Ok(()),
                        Ok(_) => {}
                        // A dropped connection is worth another try; a refused
                        // or expired process is not.
                        Err(error) if retryable(&error) => {}
                        Err(error) => return Err(error),
                    }
                }
                Err(ConnectorError::ChallengeTimeout)
            };
            match ctx
                .challenge_or_confirm(
                    Challenge::AppValidation {
                        label: "Confirm the login in the Trade Republic app".to_owned(),
                    },
                    confirmed,
                )
                .await?
            {
                None => confirmed_elsewhere = true,
                Some(ChallengeResponse::Validated) => {}
                Some(_) => {
                    return Err(ConnectorError::broken(
                        "unexpected answer to an in-app confirmation",
                    ));
                }
            }
        }

        // The app confirmation reaches the bank asynchronously: poll the
        // process until the bank reports it confirmed, then refresh.
        if !confirmed_elsewhere {
            self.await_confirmation(jar, &process_id, &device).await?;
        }

        // The session is only as good as a request it authenticates.
        match self.refresh(jar).await? {
            200 => Ok(()),
            401 | 403 => Err(ConnectorError::AuthFailed),
            status => Err(unexpected_status("session refresh after login", status)),
        }
    }

    /// Polls the login process until the bank reports it confirmed. Bounded:
    /// the confirmation expires on the app's own countdown.
    async fn await_confirmation(
        &self,
        jar: &mut Session,
        process_id: &str,
        device: &str,
    ) -> Result<(), ConnectorError> {
        for attempt in 0..CONFIRMATION_ATTEMPTS {
            match self.login_process(jar, process_id, device).await {
                Ok(process) if process.is_confirmed() => return Ok(()),
                Ok(_) => {}
                // A dropped connection is worth another try; a refused or
                // expired process is not.
                Err(error) if retryable(&error) => {}
                Err(error) => return Err(error),
            }
            if attempt + 1 < CONFIRMATION_ATTEMPTS {
                pause(CONFIRMATION_INTERVAL).await;
            }
        }
        Err(ConnectorError::ChallengeTimeout)
    }

    async fn login_process(
        &self,
        jar: &mut Session,
        process_id: &str,
        device: &str,
    ) -> Result<protocol::LoginProcess, ConnectorError> {
        let path = protocol::login_process_path(process_id)?;
        let url = protocol::api_url(&path)?;
        let response = self
            .send(jar, self.login_headers(HttpRequest::get(url), device))
            .await?;
        if !response.is_success() {
            let status = response.status();
            // A 5xx is the bank being briefly unavailable: retry it as a
            // network error instead of calling the connector broken.
            if (500..=599).contains(&status) {
                return Err(unexpected_status("login process", status));
            }
            // An expired process (the user let the in-app countdown lapse) is
            // action required, not a broken connector: 404/410 mean it is
            // gone, and a body code can say the same or more precisely.
            if matches!(status, 404 | 410) {
                return Err(ConnectorError::ChallengeTimeout);
            }
            if let Some(code) = response
                .json::<protocol::LoginProcess>()
                .ok()
                .and_then(|process| process.refusal().map(str::to_owned))
            {
                return Err(refusal_error(&code));
            }
            return Err(match status {
                401 | 403 => ConnectorError::AuthFailed,
                other => unexpected_status("login process", other),
            });
        }
        response.json()
    }

    /// Opens the cookie-authenticated WebSocket.
    async fn open_ws(&self, jar: &mut Session) -> Result<WsSession, ConnectorError> {
        let client = self
            .ws
            .as_ref()
            .ok_or_else(|| ConnectorError::broken("no WebSocket client available"))?;
        let cookies = jar.cookie_header().ok_or(ConnectorError::SessionExpired)?;
        WsSession::open(client, &cookies, LOCALE).await
    }
}

/// A name no other account of this connection already uses.
fn unique_name(used: &mut std::collections::BTreeSet<String>, base: &str) -> String {
    if used.insert(base.to_owned()) {
        return base.to_owned();
    }
    let mut index = 2;
    loop {
        let candidate = format!("{base} {index}");
        if used.insert(candidate.clone()) {
            return candidate;
        }
        index += 1;
    }
}

/// A 5xx is the bank being briefly unavailable, not a protocol change: the
/// engine retries `Network`, while `Broken` stops the job and marks the
/// connector broken.
fn unexpected_status(context: &str, status: u16) -> ConnectorError {
    if (500..=599).contains(&status) {
        ConnectorError::Network(format!("{context}: bank server error {status}"))
    } else {
        ConnectorError::broken(format!("{context}: unexpected status {status}"))
    }
}

fn refusal_error(code: &str) -> ConnectorError {
    match code {
        "TOO_MANY_REQUESTS" => ConnectorError::RateLimited { retry_after: None },
        "VALIDATION_CODE_INVALID" | "VALIDATION_CODE_ALREADY_USED" => ConnectorError::OtpRejected,
        "PROCESS_GONE" => ConnectorError::ChallengeTimeout,
        "ALREADY_PROCESSED" | "NOT_FOUND" => ConnectorError::AuthFailed,
        // An unexpected code names no personal data and is what makes a
        // protocol change diagnosable: keep it, filtered to its alphabet.
        other => ConnectorError::broken(format!(
            "login refused ({})",
            other
                .chars()
                .filter(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || *c == '_')
                .take(40)
                .collect::<String>()
        )),
    }
}

/// A read timeout is the bank staying silent (a ticker between two trades),
/// not a failure: it ends quote collection with what arrived.
fn is_timeout(error: &ConnectorError) -> bool {
    matches!(error, ConnectorError::Network(message) if message == "timeout")
}

/// Whether a login-process read is worth retrying: a dropped connection is,
/// a refused or expired process is not.
fn retryable(error: &ConnectorError) -> bool {
    matches!(
        error,
        ConnectorError::Network(_) | ConnectorError::RateLimited { .. }
    )
}

#[async_trait]
impl BankConnector for TradeRepublic {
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
        // 1. A saved session is refreshed, never trusted blindly: the call
        //    cannot trigger a 2FA, so Unattended runs may make it too.
        if !jar.is_empty() {
            match self.refresh(&mut jar).await? {
                200 => return Ok(LoginOutcome::new(jar.write()?)),
                // 2. Refused: the session is over and a fresh login needs the
                //    user. Stop BEFORE sending anything that could ask for a
                //    code.
                401 | 403 => {}
                status => return Err(unexpected_status("session refresh", status)),
            }
        }
        if ctx.is_unattended() {
            return Err(ConnectorError::ScaRequired);
        }
        self.full_login(ctx, &mut jar).await?;
        Ok(LoginOutcome::new(jar.write()?))
    }

    async fn accounts(&self, s: &SessionBlob) -> Result<Vec<RemoteAccount>, ConnectorError> {
        let mut jar = Session::read(s)?;
        // One connection gives both the account pairs and the cash balance.
        let mut socket = self.open_ws(&mut jar).await?;
        let pairs = pairs_on(&mut socket).await;
        // A failed subscription still closes the socket before the error
        // surfaces, as every other reader does.
        let cash_balance = if pairs.is_ok() {
            cash_on(&mut socket).await
        } else {
            None
        };
        socket.close().await;
        let pairs = pairs?;
        if pairs.is_empty() {
            // Without a bank-issued id the connector cannot name the accounts
            // safely: a made-up id could adopt another login's account.
            return Err(ConnectorError::broken(
                "the bank lists no securities account",
            ));
        }
        let cash_number = data::cash_account_number(&pairs)
            .ok_or_else(|| ConnectorError::broken("the bank lists no cash account number"))?;
        let mut accounts = vec![
            RemoteAccount::new(
                RemoteAccountId::new(format!("{CASH_ID_PREFIX}{cash_number}")),
                AccountKind::Checking,
                CASH_ACCOUNT_NAME,
                Currency::EUR,
            )
            .with_balance_minor(cash_balance),
        ];
        // Two pairs of the same product (a closed wrapper beside its active
        // one, say) must not share a name: "TR PEA", "TR PEA 2".
        let mut used = std::collections::BTreeSet::new();
        used.insert(CASH_ACCOUNT_NAME.to_owned());
        accounts.extend(pairs.into_iter().map(|pair| {
            RemoteAccount::new(
                RemoteAccountId::new(pair.securities),
                AccountKind::Investment,
                unique_name(&mut used, &data::product_name(&pair.product)),
                Currency::EUR,
            )
        }));
        Ok(accounts)
    }

    async fn transactions(
        &self,
        s: &SessionBlob,
        account: &RemoteAccountId,
        since: NaiveDate,
    ) -> Result<Vec<RemoteTransaction>, ConnectorError> {
        // The event log mixes cash and securities movements and belongs to the
        // cash account; the securities account only holds positions.
        if !account.as_str().starts_with(CASH_ID_PREFIX) {
            return Ok(Vec::new());
        }
        let mut jar = Session::read(s)?;
        let mut socket = self.open_ws(&mut jar).await?;
        let result = timeline(&mut socket, since, &self.clock).await;
        socket.close().await;
        let out = result?;
        // Trade Republic gives ids, but the engine needs one on every booked
        // row: a missing id gets a stable synthetic one.
        Ok(synthesize_remote_ids(out, self.clock.last_complete_day()))
    }

    async fn positions(
        &self,
        s: &SessionBlob,
        account: &RemoteAccountId,
    ) -> Result<Vec<RemotePosition>, ConnectorError> {
        // Only the securities account holds positions.
        if account.as_str().starts_with(CASH_ID_PREFIX) {
            return Ok(Vec::new());
        }
        let mut jar = Session::read(s)?;
        let mut socket = self.open_ws(&mut jar).await?;
        let positions = portfolio(&mut socket, account).await;
        socket.close().await;
        let positions = positions?;
        // `quotes` runs next in the same sync: reuse this snapshot instead of
        // asking the bank for the portfolio again.
        self.remember_portfolio(account.as_str(), &positions);
        Ok(positions)
    }

    async fn quotes(
        &self,
        s: &SessionBlob,
        account: &RemoteAccountId,
    ) -> Result<Vec<RemoteQuote>, ConnectorError> {
        // Only the securities account has prices.
        if account.as_str().starts_with(CASH_ID_PREFIX) {
            return Ok(Vec::new());
        }
        let mut jar = Session::read(s)?;
        let mut socket = self.open_ws(&mut jar).await?;
        let positions = match self.cached_portfolio(account.as_str()) {
            Some(positions) => positions,
            None => {
                let positions = portfolio(&mut socket, account).await?;
                self.remember_portfolio(account.as_str(), &positions);
                positions
            }
        };
        let result = quotes_on(&mut socket, positions).await;
        socket.close().await;
        result
    }
}

/// The securities account pairs, from `accountPairs`. The bank's own ids are
/// the only safe account identities: a missing topic fails the sync rather
/// than falling back to an id another login could share.
async fn pairs_on(socket: &mut WsSession) -> Result<Vec<data::AccountPair>, ConnectorError> {
    let id = socket.subscribe(protocol::topic_account_pairs()).await?;
    match socket.answer(&id).await? {
        Some(value) => Ok(data::account_pairs(&value)),
        None => Err(ConnectorError::broken(
            "the bank sent no account pairs before closing the subscription",
        )),
    }
}

/// The cash balance, from the `cash` topic. Best effort: an unrecognised
/// shape leaves the balance unknown rather than failing the sync.
async fn cash_on(socket: &mut WsSession) -> Option<i64> {
    let id = socket.subscribe(protocol::topic_cash()).await.ok()?;
    socket
        .answer(&id)
        .await
        .ok()
        .flatten()
        .and_then(|value| data::cash_minor(&value))
}

/// One walk of `timelineTransactions`, newest first. `since` bounds it: the
/// page that crosses it is kept, the older rows it carried are not.
async fn timeline(
    socket: &mut WsSession,
    since: NaiveDate,
    clock: &Clock,
) -> Result<Vec<RemoteTransaction>, ConnectorError> {
    let mut out = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..protocol::MAX_PAGES {
        let id = socket
            .subscribe(protocol::topic_timeline(cursor.as_deref()))
            .await?;
        let Some(page) = socket.answer(&id).await? else {
            break;
        };
        let rows = data::transactions(&page, clock);
        let reached_since = rows.iter().any(|row| row.booking_date < since);
        out.extend(rows);
        if reached_since {
            break;
        }
        match data::next_cursor(&page) {
            Some(next) if Some(&next) != cursor.as_ref() => cursor = Some(next),
            _ => break,
        }
    }
    out.retain(|row| row.booking_date >= since);
    Ok(out)
}

/// The holdings of `account`, from `compactPortfolioByType`.
async fn portfolio(
    socket: &mut WsSession,
    account: &RemoteAccountId,
) -> Result<Vec<RemotePosition>, ConnectorError> {
    let topic = protocol::topic_compact_portfolio(account.as_str());
    let id = socket.subscribe(topic).await?;
    match socket.answer(&id).await? {
        Some(value) => data::positions(&value).ok_or_else(|| {
            ConnectorError::broken("the portfolio answer has an unrecognised shape")
        }),
        // A subscription that completes without data says nothing: an empty
        // list here would wipe the account's holdings and quotes.
        None => Err(ConnectorError::broken(
            "the portfolio subscription completed without data",
        )),
    }
}

/// A live quote per held instrument, read from the ticker subscription the
/// bank answers with its last trade. Each instrument is first asked for its
/// venues, so a title not listed on LSX is still priced on a real one.
async fn quotes_on(
    socket: &mut WsSession,
    positions: Vec<RemotePosition>,
) -> Result<Vec<RemoteQuote>, ConnectorError> {
    let isins: Vec<String> = positions
        .into_iter()
        .filter_map(|position| position.isin)
        .take(protocol::MAX_QUOTES)
        .collect();
    if isins.is_empty() {
        return Ok(Vec::new());
    }

    // 1. The instrument answers name the venues (`exchangeIds`).
    let mut instrument_subs = std::collections::BTreeMap::new();
    for isin in &isins {
        let id = socket.subscribe(protocol::topic_instrument(isin)).await?;
        instrument_subs.insert(id, isin.clone());
    }
    let mut exchanges: std::collections::BTreeMap<String, String> =
        std::collections::BTreeMap::new();
    let mut pending: std::collections::BTreeSet<String> = instrument_subs.keys().cloned().collect();
    for _ in 0..(instrument_subs.len() * 4 + protocol::MAX_FRAMES_PER_ANSWER) {
        match socket.next_update().await {
            Ok(Some(Update::Data {
                subscription,
                value,
            })) => {
                if pending.remove(&subscription)
                    && let Some(isin) = instrument_subs.get(&subscription)
                {
                    exchanges.insert(isin.clone(), data::ticker_exchange(&value));
                }
            }
            Ok(Some(_)) => {}
            Ok(None) => break,
            Err(error) if is_timeout(&error) => break,
            Err(error) => return Err(error),
        }
        if pending.is_empty() {
            break;
        }
    }

    // Their frames must not consume the tickers' read budget.
    for id in instrument_subs.keys() {
        if let Err(error) = socket.unsubscribe(id).await {
            // The connection is going away anyway: the tickers' answers decide.
            tracing::debug!(
                error = %error,
                "could not end an instrument subscription"
            );
            break;
        }
    }

    // 2. One ticker per instrument, on its venue (LSX by default).
    let mut by_subscription = std::collections::BTreeMap::new();
    for isin in &isins {
        let exchange = exchanges.get(isin).map(String::as_str).unwrap_or("LSX");
        let id = socket
            .subscribe(protocol::topic_ticker(isin, exchange))
            .await?;
        by_subscription.insert(id, isin.clone());
    }
    if by_subscription.is_empty() {
        return Ok(Vec::new());
    }
    let mut quotes = Vec::new();
    let mut pending: std::collections::BTreeSet<String> = by_subscription.keys().cloned().collect();
    // A ticker stays silent between two trades: the loop ends on the SDK's
    // read timeout, or once every subscription answered.
    for _ in 0..(by_subscription.len() * 4 + protocol::MAX_FRAMES_PER_ANSWER) {
        match socket.next_update().await {
            Ok(Some(Update::Data {
                subscription,
                value,
            })) => {
                if pending.remove(&subscription)
                    && let Some(isin) = by_subscription.get(&subscription)
                    && let Some((price, currency, quoted_at)) = data::quote(&value)
                {
                    quotes.push(
                        RemoteQuote::new(isin.clone(), price, currency).with_quoted_at(quoted_at),
                    );
                }
            }
            Ok(Some(_)) => {}
            Ok(None) => break,
            Err(error) if is_timeout(&error) => break,
            Err(error) => return Err(error),
        }
        if pending.is_empty() {
            break;
        }
    }
    Ok(quotes)
}

#[cfg(test)]
mod tests {
    use super::unique_name;
    use std::collections::BTreeSet;

    #[test]
    fn account_names_do_not_collide() {
        let mut used = BTreeSet::new();
        assert_eq!(unique_name(&mut used, "TR PEA"), "TR PEA");
        assert_eq!(unique_name(&mut used, "TR PEA"), "TR PEA 2");
        assert_eq!(unique_name(&mut used, "TR PEA"), "TR PEA 3");
        assert_eq!(unique_name(&mut used, "TR Titres"), "TR Titres");
    }
}
