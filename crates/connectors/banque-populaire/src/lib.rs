// SPDX-License-Identifier: AGPL-3.0-or-later
//! Banque Populaire (BPCE) direct connector. `Experimental`.
//!
//! A clean-room implementation of the protocol measured by the S2 study
//! (`docs/spikes/S2-banque-populaire.md`) and its probe
//! (`spikes/banque-populaire/`); protocol notes, endpoints and every OTP
//! trigger are in `docs/connectors/banque-populaire/protocol.md`.
//!
//! - **Login** (interactive): identifier, then the password typed on a
//!   virtual keypad of ten `{id, image}` keys ([`keypad`]), then a Sécur'Pass
//!   approval in the bank's app ([`solde_connector_sdk::Challenge::AppValidation`]
//!   and polling) when the bank does not trust the device yet. The device id
//!   (`termId`) is kept in the session: after one approved Sécur'Pass, the
//!   bank asks for the password only.
//! - **Session**: the bank's IAG session lives 10 minutes idle and 4 hours at
//!   most, and its access token 269 seconds with no refresh token. An
//!   unattended sync mints a new token from the session cookie alone (the
//!   silent `sso` tree) while the session lives, and otherwise stops without
//!   any request.
//! - **Unattended re-login** (ADR-0005): implemented, but declared in the
//!   manifest only once the study proved its three facts
//!   ([`RELOGIN_ACTIVATED`]).
//! - **Data**: accounts from the synthesis (current account, savings, a
//!   revolving credit without balance), transactions from the PFM endpoint,
//!   50 rows a page, paged by `skip` back to the requested day and capped.
//!
//! The access token carries write scopes: read-only holds because this crate
//! calls no write endpoint, and every request is checked against
//! `https://*.banquepopulaire.fr`.

mod data;
pub mod keypad;
mod login;
mod protocol;
mod session;

use std::sync::Mutex;

use solde_connector_sdk::crypto;
use solde_connector_sdk::http::HttpClient;
use solde_connector_sdk::{
    BankConnector, Capabilities, Clock, ConnectorEnv, ConnectorError, ConnectorManifest,
    CredentialField, CredentialKind, LoginContext, LoginOutcome, NaiveDate, RemoteAccount,
    RemoteAccountId, RemoteTransaction, SessionBlob, Stability, async_trait,
};

pub use keypad::KeypadDigits;

use crate::login::{Flow, Mode};
use crate::protocol::BankConfig;
use crate::session::{Jar, Session, Token};

/// Connector id.
pub const ID: &str = "banque-populaire";

/// Whether the three facts of ADR-0005 § 5 are proven for Banque Populaire
/// (S2 § 7 items 1 to 3) and recorded in the ADR's amendment note. Until
/// then the manifest does not declare
/// [`Capabilities::unattended_relogin`], so the engine never builds a
/// re-login context for this connector, and a re-login context it got
/// anyway stops before any request. Flipping it also sends the first
/// `authenticate` call of a re-login unmarked, which condition 1 must have
/// proven harmless.
pub const RELOGIN_ACTIVATED: bool = false;

/// What Banque Populaire needs from the user, and what it can fetch.
pub fn manifest() -> ConnectorManifest {
    let capabilities = Capabilities::none().with_accounts().with_transactions();
    ConnectorManifest {
        id: ID,
        display_name: "Banque Populaire",
        capabilities: if RELOGIN_ACTIVATED {
            capabilities.with_unattended_relogin()
        } else {
            capabilities
        },
        credential_fields: vec![
            CredentialField {
                name: "identifier",
                label: "Identifier",
                kind: CredentialKind::Text,
            },
            CredentialField {
                name: "password",
                label: "Password",
                kind: CredentialKind::Secret,
            },
            CredentialField {
                name: "region",
                label: "Regional bank code (5 digits)",
                kind: CredentialKind::Text,
            },
        ],
        stability: Stability::Experimental,
    }
}

/// What one login left in memory for the data calls of the same sync: the
/// cookie jar and token as they are now (the saved blob cannot be updated
/// after `login`), and the bank's configuration.
struct Live {
    key: String,
    region: String,
    config: BankConfig,
    jar: Jar,
    token: Option<Token>,
}

pub struct BanquePopulaire {
    http: HttpClient,
    clock: Clock,
    keypad: KeypadDigits,
    relogin_activated: bool,
    live: Mutex<Option<Live>>,
}

impl BanquePopulaire {
    /// A connector for one connection, with the HTTP client and clock of
    /// `env`, and the keypad images compiled in ([`keypad::KNOWN_KEYS`]).
    pub fn new(env: ConnectorEnv) -> Result<Self, ConnectorError> {
        Ok(Self {
            http: env.http,
            clock: env.clock,
            keypad: KeypadDigits::known(),
            relogin_activated: RELOGIN_ACTIVATED,
            live: Mutex::new(None),
        })
    }

    /// The same connector reading the keypad with `keypad` instead of the
    /// compiled table (tests, and checking a table recorded from the study).
    pub fn with_keypad(mut self, keypad: KeypadDigits) -> Self {
        self.keypad = keypad;
        self
    }

    fn now(&self) -> i64 {
        self.clock.now().timestamp()
    }

    /// The live state of `session`'s login: the one this instance kept, or a
    /// new one from the blob (its configuration read again).
    async fn take_live(&self, blob: &SessionBlob) -> Result<Live, ConnectorError> {
        let session = Session::read(blob).ok_or(ConnectorError::SessionExpired)?;
        let kept = self
            .live
            .lock()
            .map_err(|_| ConnectorError::broken("connector state poisoned"))?
            .take()
            .filter(|live| live.key == session.key);
        if let Some(live) = kept {
            return Ok(live);
        }
        if !session.alive(self.now()) {
            return Err(ConnectorError::SessionExpired);
        }
        let region = protocol::valid_region(&session.region)?;
        let mut jar = session.jar;
        let config = Flow::new(self, &mut jar, &region).config().await?;
        Ok(Live {
            key: session.key,
            region,
            config,
            jar,
            token: session.token,
        })
    }

    fn keep_live(&self, live: Live) {
        if let Ok(mut slot) = self.live.lock() {
            *slot = Some(live);
        }
    }

    /// A usable access token for `live`, minted silently from the session
    /// cookie when the current one is missing or about to expire.
    async fn token(&self, live: &mut Live) -> Result<String, ConnectorError> {
        let now = self.now();
        if let Some(token) = live.token.as_ref().filter(|t| t.usable(now)) {
            return Ok(token.value.clone());
        }
        live.token = None;
        let minted = Flow::new(self, &mut live.jar, &live.region)
            .silent_token(&live.config)
            .await?
            .ok_or(ConnectorError::SessionExpired)?;
        let value = minted.value.clone();
        live.token = Some(minted);
        Ok(value)
    }

    /// Reuses `prev` silently when its bank session still lives.
    async fn reuse(&self, prev: Session) -> Result<Option<LoginOutcome>, ConnectorError> {
        let now = self.now();
        if !prev.alive(now) {
            return Ok(None);
        }
        let region = protocol::valid_region(&prev.region)?;
        let mut session = prev;
        let mut flow = Flow::new(self, &mut session.jar, &region);
        let config = flow.config().await?;
        let Some(token) = flow.silent_token(&config).await? else {
            return Ok(None);
        };
        session.last_activity = self.now();
        session.token = Some(token);
        Ok(Some(self.outcome(session, config)?))
    }

    /// A password login (interactive, or the ADR-0005 re-login).
    async fn password_login(
        &self,
        ctx: &LoginContext<'_>,
        mode: Mode,
        term_id: String,
    ) -> Result<LoginOutcome, ConnectorError> {
        let creds = ctx.credentials_required()?;
        let region = protocol::valid_region(creds.expose_required("region")?)?;
        // A fresh jar: the old session is dead, its cookies are not needed.
        let mut jar = Jar::default();
        let mut flow = Flow::new(self, &mut jar, &region);
        let config = flow.config().await?;
        let token = flow.password_login(ctx, &config, mode, &term_id).await?;
        let now = self.now();
        let mut session = Session::new(crypto::random_token(16)?, region, term_id, jar, now);
        session.token = Some(token);
        self.outcome(session, config)
    }

    /// Saves the session and keeps its live state for the data calls. No
    /// expiry is announced: the bank session is minutes long, and the
    /// engine's `valid_until` is for consents the owner renews.
    fn outcome(
        &self,
        session: Session,
        config: BankConfig,
    ) -> Result<LoginOutcome, ConnectorError> {
        let blob = session.write()?;
        self.keep_live(Live {
            key: session.key,
            region: session.region,
            config,
            jar: session.jar,
            token: session.token,
        });
        Ok(LoginOutcome::new(blob))
    }
}

#[async_trait]
impl BankConnector for BanquePopulaire {
    fn manifest(&self) -> ConnectorManifest {
        manifest()
    }

    async fn login(
        &self,
        ctx: &LoginContext<'_>,
        prev: Option<SessionBlob>,
    ) -> Result<LoginOutcome, ConnectorError> {
        let prev = prev.as_ref().and_then(Session::read);
        let had_session = prev.is_some();
        // The device the bank may trust, kept across logins.
        let term_id = prev.as_ref().map(|session| session.term_id.clone());

        // 1. A bank session that still lives: a new token from its cookie,
        //    no credential, no interaction, nothing marked.
        if let Some(prev) = prev
            && let Some(outcome) = self.reuse(prev).await?
        {
            return Ok(outcome);
        }

        // 2. ADR-0005: a password re-login, only on a device the bank
        //    already trusts, and only once the study proved it safe.
        if ctx.is_relogin() {
            let Some(term_id) = term_id.filter(|_| self.relogin_activated) else {
                return Err(ConnectorError::ScaRequired);
            };
            return self.password_login(ctx, Mode::Relogin, term_id).await;
        }

        // 3. Unattended: nothing else to try, and nothing is sent.
        if ctx.is_unattended() {
            return Err(if had_session {
                ConnectorError::SessionExpired
            } else {
                ConnectorError::ScaRequired
            });
        }

        // 4. The owner is there: the full login, on the same device when
        //    there is one (so its trust is kept), else a new one.
        let term_id = match term_id {
            Some(term_id) => term_id,
            None => crypto::uuid_v4()?,
        };
        self.password_login(ctx, Mode::Interactive, term_id).await
    }

    async fn accounts(&self, s: &SessionBlob) -> Result<Vec<RemoteAccount>, ConnectorError> {
        let mut live = self.take_live(s).await?;
        let accounts = self.fetch_accounts(&mut live).await;
        self.keep_live(live);
        accounts
    }

    async fn transactions(
        &self,
        s: &SessionBlob,
        account: &RemoteAccountId,
        since: NaiveDate,
    ) -> Result<Vec<RemoteTransaction>, ConnectorError> {
        let mut live = self.take_live(s).await?;
        let transactions = self.fetch_transactions(&mut live, account, since).await;
        self.keep_live(live);
        transactions
    }
}

#[cfg(test)]
mod relogin_tests;
