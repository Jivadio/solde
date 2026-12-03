// SPDX-License-Identifier: AGPL-3.0-or-later
//! Enable Banking aggregator connector.
//!
//! Enable Banking authenticates the *application* with an RS256 JWT signed by
//! its private key, and the *owner* once, on the bank's own consent page.
//! After that, every sync is plain authenticated HTTP: no browser, no OTP.
//!
//! | Request | Purpose |
//! |---|---|
//! | `POST /auth` | start a consent (an SCA: interactive only) |
//! | `POST /sessions` | exchange the callback code for a session |
//! | `GET /sessions/{id}` | session state and the shared accounts |
//! | `GET /accounts/{uid}/balances` | balances of one account |
//! | `GET /accounts/{uid}/transactions` | booked or pending rows, paginated |
//!
//! The protocol, the mapping to the SDK and the known limits are documented in
//! `docs/connectors/enable-banking/protocol.md`.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use solde_connector_sdk::http::{HttpClient, HttpRequest, HttpResponse, Url};
use solde_connector_sdk::ids::synthesize_remote_ids;
use solde_connector_sdk::{
    AccountKind, Aspsp, BankConnector, Capabilities, Challenge, ChallengeResponse, Clock,
    ConnectorEnv, ConnectorError, ConnectorManifest, CredentialField, CredentialKind,
    CredentialSet, Currency, DateTime, JwtClaims, LoginContext, LoginOutcome, NaiveDate,
    RemoteAccount, RemoteAccountId, RemoteTransaction, RequestSigner, SecretString, SessionBlob,
    Stability, TransactionStatus, Utc, async_trait, rs256_jwt,
};

/// Connector id.
pub const ID: &str = "enable-banking";

const BASE_URL: &str = "https://api.enablebanking.com/";

/// Safety net against a bank that never stops paginating.
const MAX_PAGES: u32 = 50;

/// The consent lifetime we ask for, in days. Enable Banking caps it at the
/// bank's own maximum, and the session response says what was granted.
const CONSENT_DAYS: i64 = 180;

/// One JWT per request, well under the 24-hour cap.
const JWT_TTL_SECONDS: i64 = 3_600;

/// What the user types to connect. The ASPSP is identified by its exact
/// `GET /aspsps` name and country (regional brands such as `Banque Populaire
/// Rives de Paris` are separate ASPSPs). The connector can list them for the
/// application ([`EnableBanking::aspsps`]), so the form offers a picker; the
/// fields stay in the manifest for manual entry.
pub fn manifest() -> ConnectorManifest {
    ConnectorManifest {
        id: ID,
        display_name: "Enable Banking",
        capabilities: Capabilities::none().with_accounts().with_transactions(),
        credential_fields: vec![
            CredentialField {
                name: "application_id",
                label: "Application ID",
                kind: CredentialKind::Text,
            },
            CredentialField {
                name: "aspsp_name",
                label: "Bank name",
                kind: CredentialKind::Text,
            },
            CredentialField {
                name: "aspsp_country",
                label: "Bank country (ISO 3166-1 alpha-2)",
                kind: CredentialKind::Text,
            },
            CredentialField {
                name: "private_key",
                label: "Application private key (PEM)",
                kind: CredentialKind::SigningKey,
            },
        ],
        stability: Stability::Experimental,
    }
}

/// One Enable Banking connection.
pub struct EnableBanking {
    http: HttpClient,
    clock: Clock,
    signer: Option<Arc<dyn RequestSigner>>,
    base: Url,
    /// `identification_hash -> uid`, refreshed whenever the accounts are
    /// listed. The API's own account ids change at each consent; the hash does
    /// not.
    account_uids: Mutex<HashMap<String, String>>,
}

impl EnableBanking {
    /// One connection, using the HTTP client, clock and signing key of `env`.
    pub fn new(env: ConnectorEnv) -> Result<Self, ConnectorError> {
        let base = Url::parse(BASE_URL).map_err(|_| ConnectorError::broken("invalid base URL"))?;
        Ok(Self {
            signer: env.signer().cloned(),
            http: env.http,
            clock: env.clock,
            base,
            account_uids: Mutex::new(HashMap::new()),
        })
    }

    /// `base` + path segments, percent-encoded by the URL library.
    fn url(&self, segments: &[&str]) -> Result<Url, ConnectorError> {
        let mut url = self.base.clone();
        url.path_segments_mut()
            .map_err(|_| ConnectorError::broken("invalid base URL"))?
            .pop_if_empty()
            .extend(segments);
        Ok(url)
    }

    /// A short-lived RS256 JWT, as every request needs one.
    fn jwt(&self, application_id: &str) -> Result<SecretString, ConnectorError> {
        let signer = self
            .signer
            .as_ref()
            .ok_or_else(|| ConnectorError::broken("no signing key for this connection"))?;
        let now = self.clock.now().timestamp();
        rs256_jwt(
            signer.as_ref(),
            application_id,
            &JwtClaims {
                issuer: "enablebanking.com".to_owned(),
                audience: "api.enablebanking.com".to_owned(),
                issued_at: now,
                expires_at: now + JWT_TTL_SECONDS,
            },
        )
        .map_err(|_| ConnectorError::broken("cannot sign the request"))
    }

    /// Adds the `Authorization: Bearer <JWT>` header.
    fn signed(
        &self,
        application_id: &str,
        request: HttpRequest,
    ) -> Result<HttpRequest, ConnectorError> {
        let token = self.jwt(application_id)?;
        Ok(request.header("authorization", &format!("Bearer {}", token.expose())))
    }

    /// Sends a data request and maps the statuses the SDK leaves to us.
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, ConnectorError> {
        let response = self.http.send(request).await?;
        match response.status() {
            200..=299 => Ok(response),
            // Every data call is session-scoped. A 401 is the session (or the
            // application token) being refused, and a 404 an account the
            // session no longer shares: both mean a fresh consent.
            401 | 404 => Err(ConnectorError::SessionExpired),
            500..=599 => Err(ConnectorError::Network(format!(
                "bank server error {}",
                response.status()
            ))),
            _ => Err(refusal(&response)),
        }
    }

    /// `GET /sessions/{id}`, signed. The session lists account ids and stable
    /// hashes; names, currencies and IBANs come from `GET /accounts/{uid}/details`.
    async fn session_state(&self, session: &Session) -> Result<WireSessionState, ConnectorError> {
        let url = self.url(&["sessions", &session.session_id])?;
        let request = self.signed(&session.application_id, HttpRequest::get(url))?;
        self.send(request).await?.json()
    }

    /// `GET /accounts/{uid}/details`, signed: one account's metadata.
    async fn account_details(
        &self,
        session: &Session,
        uid: &str,
    ) -> Result<WireAccount, ConnectorError> {
        let url = self.url(&["accounts", uid, "details"])?;
        let request = self.signed(&session.application_id, HttpRequest::get(url))?;
        self.send(request).await?.json()
    }

    /// The longest consent this ASPSP accepts, from `GET /aspsps`. The bank
    /// refuses a longer `valid_until` instead of shortening it.
    async fn aspsp_max_consent_seconds(
        &self,
        application_id: &str,
        name: &str,
        country: &str,
    ) -> Result<u64, ConnectorError> {
        let mut url = self.url(&["aspsps"])?;
        url.query_pairs_mut()
            .append_pair("country", country)
            .append_pair("psu_type", "personal");
        let request = self.signed(application_id, HttpRequest::get(url))?;
        let page: WireAspsps = self.send(request).await?.json()?;
        let found = page
            .aspsps
            .iter()
            .find(|aspsp| aspsp.name == name && aspsp.country.eq_ignore_ascii_case(country))
            .or_else(|| {
                page.aspsps.iter().find(|aspsp| {
                    aspsp.name.eq_ignore_ascii_case(name)
                        && aspsp.country.eq_ignore_ascii_case(country)
                })
            })
            .ok_or_else(|| ConnectorError::broken("the bank is not in GET /aspsps"))?;
        if found.maximum_consent_validity <= 0 {
            return Err(ConnectorError::broken(
                "the bank announced no maximum consent validity",
            ));
        }
        Ok(found.maximum_consent_validity as u64)
    }

    /// `GET /accounts/{uid}/balances`: the balance closest to the booked one,
    /// in the account's own currency.
    async fn balance(
        &self,
        session: &Session,
        uid: &str,
        account_currency: Currency,
    ) -> Result<Option<i64>, ConnectorError> {
        let url = self.url(&["accounts", uid, "balances"])?;
        let request = self.signed(&session.application_id, HttpRequest::get(url))?;
        let page: WireBalances = self.send(request).await?.json()?;
        let Some(wire) = pick_balance(&page.balances) else {
            return Ok(None);
        };
        let balance_currency = currency(&wire.balance_amount.currency)?;
        if balance_currency != account_currency {
            // The SDK's balance is in the account's currency: never relabel
            // another one.
            return Ok(None);
        }
        Ok(account_currency.parse_minor(&wire.balance_amount.amount))
    }

    /// The API account id behind a stable `identification_hash`, from the
    /// listing cache or a fresh session read.
    async fn uid_for(
        &self,
        session: &Session,
        account: &RemoteAccountId,
    ) -> Result<String, ConnectorError> {
        if let Ok(cache) = self.account_uids.lock()
            && let Some(uid) = cache.get(account.as_str())
        {
            return Ok(uid.clone());
        }
        let state = self.session_state(session).await?;
        let mut found = None;
        if let Ok(mut cache) = self.account_uids.lock() {
            for wire in &state.accounts_data {
                cache.insert(wire.identification_hash.clone(), wire.uid.clone());
                if wire.identification_hash == account.as_str() {
                    found = Some(wire.uid.clone());
                }
            }
        }
        found.ok_or_else(|| ConnectorError::broken("account not in the session"))
    }

    /// One transaction page loop for `status` (`BOOK` or `PDNG`).
    async fn fetch(
        &self,
        session: &Session,
        uid: &str,
        since: NaiveDate,
        status: &str,
    ) -> Result<Vec<RemoteTransaction>, ConnectorError> {
        let mut rows = Vec::new();
        let mut continuation: Option<String> = None;
        let mut seen: BTreeSet<String> = BTreeSet::new();
        let mut pages = 0_u32;
        loop {
            pages += 1;
            if pages > MAX_PAGES {
                return Err(ConnectorError::broken("too many transaction pages"));
            }
            let mut url = self.url(&["accounts", uid, "transactions"])?;
            {
                let mut query = url.query_pairs_mut();
                query.append_pair("date_from", &since.format("%Y-%m-%d").to_string());
                query.append_pair("transaction_status", status);
                if let Some(key) = &continuation {
                    query.append_pair("continuation_key", key);
                }
            }
            let request = self.signed(&session.application_id, HttpRequest::get(url))?;
            let page: WireTransactions = self.send(request).await?.json()?;
            for wire in page.transactions {
                if let Some(row) = transaction(wire)? {
                    rows.push(row);
                }
            }
            match page.continuation_key {
                Some(key) if key.is_empty() => break,
                Some(key) => {
                    // A key seen before would loop forever: A -> B -> A.
                    if !seen.insert(key.clone()) {
                        return Err(ConnectorError::broken("pagination loops"));
                    }
                    continuation = Some(key);
                }
                None => break,
            }
        }
        Ok(rows)
    }

    /// The bank's consent page, the callback, then the session exchange.
    async fn fresh_consent(&self, ctx: &LoginContext<'_>) -> Result<LoginOutcome, ConnectorError> {
        // A new consent makes the old session's account ids useless.
        if let Ok(mut cache) = self.account_uids.lock() {
            cache.clear();
        }
        let credentials = ctx.credentials_required()?;
        let application_id = credentials.expose_required("application_id")?;
        let aspsp_name = credentials.expose_required("aspsp_name")?;
        let aspsp_country = credentials
            .expose_required("aspsp_country")?
            .trim()
            .to_ascii_uppercase();
        let target = ctx
            .redirect_target()
            .ok_or_else(|| ConnectorError::broken("no consent callback is configured"))?;
        // Ask for the longest consent the bank accepts, capped by our own
        // 180-day target. Sixty seconds of margin absorbs clock skew: the bank
        // rejects anything later than its announced maximum.
        let max_seconds = self
            .aspsp_max_consent_seconds(application_id, aspsp_name, &aspsp_country)
            .await?;
        let cap = (CONSENT_DAYS * 86_400).max(0) as u64;
        let consent_seconds = max_seconds.saturating_sub(60).min(cap);
        if consent_seconds == 0 {
            return Err(ConnectorError::broken(
                "the bank accepts no consent validity",
            ));
        }
        let valid_until = DateTime::<Utc>::from_timestamp(
            self.clock.now().timestamp() + consent_seconds as i64,
            0,
        )
        .ok_or_else(|| ConnectorError::broken("invalid consent expiry"))?
        .format("%Y-%m-%dT%H:%M:%SZ")
        .to_string();

        let body = AuthRequest {
            access: AuthAccess {
                valid_until: &valid_until,
            },
            aspsp: AuthAspsp {
                name: aspsp_name,
                country: &aspsp_country,
            },
            state: target.state.expose(),
            redirect_url: target.callback_url.as_str(),
            psu_type: "personal",
        };
        let url = self.url(&["auth"])?;
        // The consent page is the SCA: mark it, and send it through the
        // context, which refuses it in Unattended mode.
        let request = self.signed(
            application_id,
            HttpRequest::post(url).json(&body)?.triggers_sca(),
        )?;
        let response = ctx.send(&self.http, request).await?;
        if !response.is_success() {
            return Err(consent_error(&response));
        }
        let auth: AuthResponse = response.json()?;

        // The consent page starts an SCA: interactive only, by construction.
        let answer = ctx
            .challenge(Challenge::Redirect {
                label: "Continue in your bank".to_owned(),
                url: auth.url,
            })
            .await?;
        let ChallengeResponse::Redirected { callback_url } = answer else {
            return Err(ConnectorError::broken(
                "unexpected answer to a consent challenge",
            ));
        };
        let params = ctx.verify_callback(&callback_url)?;
        // The bank sent the owner back without consenting.
        if params.expose("error").is_some() {
            return Err(ConnectorError::ChallengeCancelled);
        }
        let code = params.expose_required("code")?;

        let session = self.exchange_code(ctx, application_id, code).await?;
        let expiry = session.expiry()?;
        Ok(LoginOutcome::new(session.write()?).with_valid_until(expiry))
    }

    /// `POST /sessions`: the callback code becomes a session.
    async fn exchange_code(
        &self,
        ctx: &LoginContext<'_>,
        application_id: &str,
        code: &str,
    ) -> Result<Session, ConnectorError> {
        let url = self.url(&["sessions"])?;
        // A consequence of the consent, but marking it keeps a future
        // refactor from ever reaching it unattended.
        let request = self.signed(
            application_id,
            HttpRequest::post(url)
                .json(&CodeRequest { code })?
                .triggers_sca(),
        )?;
        let response = ctx.send(&self.http, request).await?;
        if !response.is_success() {
            return Err(consent_error(&response));
        }
        let wire: WireSession = response.json()?;
        let valid_until = wire
            .access
            .and_then(|access| access.valid_until)
            .ok_or_else(|| ConnectorError::broken("the session has no expiry"))?;
        Ok(Session {
            session_id: wire.session_id,
            valid_until,
            application_id: application_id.to_owned(),
        })
    }
}

#[async_trait]
impl BankConnector for EnableBanking {
    fn manifest(&self) -> ConnectorManifest {
        manifest()
    }

    async fn login(
        &self,
        ctx: &LoginContext<'_>,
        prev: Option<SessionBlob>,
    ) -> Result<LoginOutcome, ConnectorError> {
        if ctx.is_unattended() {
            let Some(blob) = prev else {
                // No session at all: only the owner can create one.
                return Err(ConnectorError::ScaRequired);
            };
            let session = Session::read(&blob)?;
            let expiry = session
                .expiry()
                .map_err(|_| ConnectorError::SessionExpired)?;
            if expiry <= self.clock.now() {
                // Known to be over: no request is sent.
                return Err(ConnectorError::SessionExpired);
            }
            return Ok(LoginOutcome::new(blob).with_valid_until(expiry));
        }

        // Interactive: reuse the saved session while it lasts, else consent.
        if let Some(blob) = prev
            && let Ok(session) = Session::read(&blob)
            && let Ok(expiry) = session.expiry()
            && expiry > self.clock.now()
        {
            return Ok(LoginOutcome::new(blob).with_valid_until(expiry));
        }
        self.fresh_consent(ctx).await
    }

    async fn accounts(&self, blob: &SessionBlob) -> Result<Vec<RemoteAccount>, ConnectorError> {
        let session = Session::read(blob)?;
        let state = self.session_state(&session).await?;
        let mut uids = HashMap::with_capacity(state.accounts_data.len());
        let mut accounts = Vec::with_capacity(state.accounts_data.len());
        for wire in &state.accounts_data {
            uids.insert(wire.identification_hash.clone(), wire.uid.clone());
            let details = self.account_details(&session, &wire.uid).await?;
            let currency = currency(details.currency.as_deref().unwrap_or_default())?;
            accounts.push(
                RemoteAccount::new(
                    RemoteAccountId::new(wire.identification_hash.clone()),
                    account_kind(details.cash_account_type.as_deref()),
                    display_name(&details),
                    currency,
                )
                .with_iban(details.account_id.as_ref().and_then(|id| id.iban.clone()))
                .with_balance_minor(self.balance(&session, &wire.uid, currency).await?),
            );
        }
        if let Ok(mut cache) = self.account_uids.lock() {
            *cache = uids;
        }
        Ok(accounts)
    }

    async fn transactions(
        &self,
        blob: &SessionBlob,
        account: &RemoteAccountId,
        since: NaiveDate,
    ) -> Result<Vec<RemoteTransaction>, ConnectorError> {
        let session = Session::read(blob)?;
        let uid = self.uid_for(&session, account).await?;
        // Read once, before the first request: a sync that runs across
        // midnight stays consistent.
        let last_complete_day = self.clock.last_complete_day();

        let mut rows = self.fetch(&session, &uid, since, "BOOK").await?;
        rows.extend(self.fetch(&session, &uid, since, "PDNG").await?);
        clear_duplicate_ids(&mut rows);
        Ok(synthesize_remote_ids(rows, last_complete_day))
    }

    async fn aspsps(
        &self,
        credentials: &CredentialSet,
        country: Option<&str>,
    ) -> Result<Vec<Aspsp>, ConnectorError> {
        let application_id = credentials.expose_required("application_id")?;
        let mut url = self.url(&["aspsps"])?;
        {
            let mut query = url.query_pairs_mut();
            if let Some(country) = country.map(str::trim).filter(|code| !code.is_empty()) {
                // Same order as the consent lookup: fixtures and logs stay
                // stable.
                query.append_pair("country", &country.to_ascii_uppercase());
            }
            query.append_pair("psu_type", "personal");
        }
        let request = self.signed(application_id, HttpRequest::get(url))?;
        let response = self.http.send(request).await?;
        if !response.is_success() {
            return Err(consent_error(&response));
        }
        let page: WireAspsps = response.json()?;
        // A bank with no consent validity cannot be connected: leave it out
        // rather than let the member pick a dead end. A BTreeSet also drops
        // duplicates and gives a stable, sorted list.
        let mut banks = BTreeSet::new();
        for wire in page.aspsps {
            let name = wire.name.trim();
            let country = wire.country.trim().to_ascii_uppercase();
            if name.is_empty() || country.len() != 2 || wire.maximum_consent_validity <= 0 {
                continue;
            }
            banks.insert((name.to_owned(), country));
        }
        Ok(banks
            .into_iter()
            .map(|(name, country)| Aspsp { name, country })
            .collect())
    }
}

// --- Session ---------------------------------------------------------

/// What Enable Banking keeps in its [`SessionBlob`]. No secret: the private
/// key stays in the vault, and the JWT is minted per request.
#[derive(Serialize, Deserialize)]
struct Session {
    session_id: String,
    /// The bank's `access.valid_until`, as it returned it.
    valid_until: String,
    /// The JWT `kid`, so an unattended sync needs no credential.
    application_id: String,
}

impl Session {
    fn read(blob: &SessionBlob) -> Result<Self, ConnectorError> {
        serde_json::from_slice(blob.expose()).map_err(|_| ConnectorError::SessionExpired)
    }

    fn write(&self) -> Result<SessionBlob, ConnectorError> {
        serde_json::to_vec(self)
            .map(SessionBlob::new)
            .map_err(|_| ConnectorError::broken("cannot encode the session"))
    }

    fn expiry(&self) -> Result<DateTime<Utc>, ConnectorError> {
        if let Ok(parsed) = DateTime::parse_from_rfc3339(&self.valid_until) {
            return Ok(DateTime::<Utc>::from_naive_utc_and_offset(
                parsed.naive_utc(),
                Utc,
            ));
        }
        // Some banks announce a whole day: the consent lasts until its end.
        let day = NaiveDate::parse_from_str(&self.valid_until, "%Y-%m-%d")
            .map_err(|_| ConnectorError::broken("invalid session expiry"))?;
        let last_moment = day
            .and_hms_opt(23, 59, 59)
            .ok_or_else(|| ConnectorError::broken("invalid session expiry"))?;
        Ok(DateTime::<Utc>::from_naive_utc_and_offset(last_moment, Utc))
    }
}

// --- Wire types ------------------------------------------------------

#[derive(Serialize)]
struct AuthRequest<'a> {
    access: AuthAccess<'a>,
    aspsp: AuthAspsp<'a>,
    state: &'a str,
    redirect_url: &'a str,
    psu_type: &'a str,
}

#[derive(Serialize)]
struct AuthAccess<'a> {
    valid_until: &'a str,
}

#[derive(Serialize)]
struct AuthAspsp<'a> {
    name: &'a str,
    country: &'a str,
}

#[derive(Deserialize)]
struct AuthResponse {
    /// The bank's consent page.
    url: String,
}

#[derive(Serialize)]
struct CodeRequest<'a> {
    code: &'a str,
}

#[derive(Deserialize)]
struct WireSession {
    session_id: String,
    #[serde(default)]
    access: Option<WireAccess>,
}

/// `GET /sessions/{id}`: account ids and stable hashes, no metadata.
#[derive(Deserialize)]
struct WireSessionState {
    #[serde(default)]
    accounts_data: Vec<WireSessionAccount>,
}

#[derive(Deserialize)]
struct WireSessionAccount {
    /// Session-scoped: only used for the data calls.
    uid: String,
    /// Stable across sessions: this is the account id the engine stores.
    identification_hash: String,
}

#[derive(Deserialize)]
struct WireAccess {
    valid_until: Option<String>,
}

/// `GET /aspsps?country=…&psu_type=…`.
#[derive(Deserialize)]
struct WireAspsps {
    #[serde(default)]
    aspsps: Vec<WireAspsp>,
}

#[derive(Deserialize)]
struct WireAspsp {
    name: String,
    #[serde(default)]
    country: String,
    /// Seconds; required by the API, `0` when a bank is not consentable.
    #[serde(default)]
    maximum_consent_validity: i64,
}

#[derive(Deserialize)]
struct WireAccount {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    product: Option<String>,
    #[serde(default)]
    currency: Option<String>,
    #[serde(default)]
    cash_account_type: Option<String>,
    #[serde(default)]
    account_id: Option<WireAccountId>,
}

#[derive(Deserialize)]
struct WireAccountId {
    #[serde(default)]
    iban: Option<String>,
}

#[derive(Deserialize)]
struct WireBalances {
    #[serde(default)]
    balances: Vec<WireBalance>,
}

#[derive(Deserialize)]
struct WireBalance {
    #[serde(default)]
    balance_type: Option<String>,
    balance_amount: WireAmount,
}

#[derive(Deserialize)]
struct WireAmount {
    amount: String,
    currency: String,
}

#[derive(Deserialize)]
struct WireTransactions {
    #[serde(default)]
    transactions: Vec<WireTransaction>,
    /// Absent or `null` on the last page; one more page follows otherwise.
    #[serde(default)]
    continuation_key: Option<String>,
}

#[derive(Deserialize)]
struct WireTransaction {
    #[serde(default)]
    entry_reference: Option<String>,
    #[serde(default)]
    booking_date: Option<String>,
    #[serde(default)]
    value_date: Option<String>,
    #[serde(default)]
    transaction_date: Option<String>,
    transaction_amount: WireAmount,
    #[serde(default)]
    credit_debit_indicator: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    remittance_information: Option<Vec<String>>,
    #[serde(default)]
    creditor: Option<WireParty>,
    #[serde(default)]
    debtor: Option<WireParty>,
}

#[derive(Deserialize)]
struct WireParty {
    #[serde(default)]
    name: Option<String>,
}

// --- Mapping ---------------------------------------------------------

/// The balance closest to what the ledger shows: `EXPECTED` (what the bank
/// considers booked), then closing/interim booked, then whatever came first.
fn pick_balance(balances: &[WireBalance]) -> Option<&WireBalance> {
    for kind in ["EXPECTED", "CLBD", "ITBD"] {
        if let Some(balance) = balances
            .iter()
            .find(|balance| balance.balance_type.as_deref() == Some(kind))
        {
            return Some(balance);
        }
    }
    balances.first()
}

fn account_kind(kind: Option<&str>) -> AccountKind {
    match kind {
        Some("SVGS") => AccountKind::Savings,
        Some("LOAN") => AccountKind::Loan,
        Some("CARD") => AccountKind::Card,
        // `CACC`, `CASH`, `OTHR` and anything new: a current account, with the
        // product kept in the name.
        _ => AccountKind::Checking,
    }
}

fn display_name(account: &WireAccount) -> String {
    match (account.name.as_deref(), account.product.as_deref()) {
        (Some(name), Some(product)) if !product.is_empty() && product != name => {
            format!("{name} ({product})")
        }
        (Some(name), _) => name.to_owned(),
        (None, Some(product)) => product.to_owned(),
        (None, None) => "Account".to_owned(),
    }
}

fn currency(code: &str) -> Result<Currency, ConnectorError> {
    Currency::new(code).map_err(|error| ConnectorError::broken(error.to_string()))
}

fn date(text: &str) -> Result<NaiveDate, ConnectorError> {
    NaiveDate::parse_from_str(text, "%Y-%m-%d").map_err(|_| ConnectorError::broken("invalid date"))
}

/// One wire transaction, or `None` when the ledger must not keep it (a
/// cancelled/rejected status, or no date at all: never invent one).
fn transaction(wire: WireTransaction) -> Result<Option<RemoteTransaction>, ConnectorError> {
    // Status decides whether the row belongs to the ledger at all, so an
    // unknown one is dropped like a cancelled/rejected row. The credit/debit
    // indicator below decides the sign of a row we already keep: guessing it
    // would corrupt the balance, so an unknown one fails the sync instead.
    let status = match wire.status.as_deref() {
        Some("BOOK") => TransactionStatus::Booked,
        Some("PDNG") => TransactionStatus::Pending,
        _ => return Ok(None),
    };
    let currency = currency(&wire.transaction_amount.currency)?;
    let amount = currency
        .parse_minor(&wire.transaction_amount.amount)
        .ok_or_else(|| ConnectorError::broken("invalid amount"))?;
    let amount = amount
        .checked_abs()
        .ok_or_else(|| ConnectorError::broken("invalid amount"))?;
    let signed = match wire.credit_debit_indicator.as_deref() {
        Some("CRDT") => amount,
        Some("DBIT") => -amount,
        _ => return Err(ConnectorError::broken("unknown credit/debit indicator")),
    };
    let value_date = wire.value_date.as_deref().map(date).transpose()?;
    let booking_date = wire
        .booking_date
        .as_deref()
        .or(wire.value_date.as_deref())
        .or(wire.transaction_date.as_deref());
    let Some(booking_date) = booking_date else {
        // A row without any date cannot be placed in the ledger.
        return Ok(None);
    };
    let row = RemoteTransaction::new(date(booking_date)?, signed, currency, label(&wire), status)
        .with_value_date(value_date)
        .with_remote_id(wire.entry_reference);
    Ok(Some(row))
}

fn label(wire: &WireTransaction) -> String {
    let mut parts: Vec<&str> = wire
        .remittance_information
        .as_deref()
        .unwrap_or_default()
        .iter()
        .map(String::as_str)
        .filter(|part| !part.trim().is_empty())
        .collect();
    if let Some(party) = wire.creditor.as_ref().or(wire.debtor.as_ref())
        && let Some(name) = party.name.as_deref().map(str::trim)
        && !name.is_empty()
    {
        parts.push(name);
    }
    parts.join(" / ")
}

/// The SDK's id helper keeps a non-empty `remote_id` as is, so two rows of the
/// same status that share one `entry_reference` would be merged by the engine.
/// When a bank repeats one, clear them all and let the helper name them.
///
/// Counted per status: a pending row and its booked version legitimately share
/// the bank's id, and the engine pairs them on it.
fn clear_duplicate_ids(rows: &mut [RemoteTransaction]) {
    let mut counts: HashMap<(TransactionStatus, String), usize> = HashMap::new();
    for row in rows.iter() {
        if let Some(id) = row.remote_id.as_deref() {
            *counts.entry((row.status, id.to_owned())).or_default() += 1;
        }
    }
    for row in rows.iter_mut() {
        if let Some(id) = row.remote_id.as_deref()
            && counts
                .get(&(row.status, id.to_owned()))
                .copied()
                .unwrap_or_default()
                > 1
        {
            row.remote_id = None;
        }
    }
}

/// `POST /auth` and `POST /sessions` failures: the user's input, a transient
/// outage, or something to investigate.
fn consent_error(response: &HttpResponse) -> ConnectorError {
    let status = response.status();
    match status {
        400 | 401 | 403 => ConnectorError::AuthFailed,
        // A transient bank or vendor outage: let the engine retry.
        500..=599 => ConnectorError::Network(format!("bank server error {status}")),
        _ => refusal(response),
    }
}

/// A non-2xx answer from the vendor. Only an identifier-shaped `error` code
/// is quoted: never the free-text `message`, which may repeat request values.
fn refusal(response: &HttpResponse) -> ConnectorError {
    let status = response.status();
    let code = response.json::<serde_json::Value>().ok().and_then(|body| {
        body.get("error")
            .and_then(|error| error.as_str())
            .filter(|code| is_error_code(code))
            .map(str::to_owned)
    });
    match code {
        Some(code) => {
            ConnectorError::broken(format!("bank refused the request ({status}: {code})"))
        }
        None => ConnectorError::broken(format!("bank refused the request ({status})")),
    }
}

/// `[A-Z0-9_]{1,64}`: the shape vendor error codes have. Anything else may be
/// free text that echoes request values, so it never reaches a log.
fn is_error_code(code: &str) -> bool {
    !code.is_empty()
        && code.len() <= 64
        && code
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
}
