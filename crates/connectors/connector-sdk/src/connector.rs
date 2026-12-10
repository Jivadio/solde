// SPDX-License-Identifier: AGPL-3.0-or-later
//! The connector trait, its manifest and its error type.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, Utc};

use crate::browser::BrowserClient;
use crate::clock::Clock;
use crate::dto::{RemoteAccount, RemoteAccountId, RemotePosition, RemoteQuote, RemoteTransaction};
use crate::http::HttpClient;
use crate::interaction::{InteractionError, LoginContext};
use crate::secret::{CredentialSet, SessionBlob};
use crate::signing::RequestSigner;
use crate::ws::WsClient;

/// Static description of a connector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectorManifest {
    /// Stable, unique id (`"fake-bank"`, `"banque-postale"`).
    pub id: &'static str,
    /// Name shown to users (a brand name, not translated).
    pub display_name: &'static str,
    pub capabilities: Capabilities,
    /// What the user must type to connect, in display order.
    pub credential_fields: Vec<CredentialField>,
    /// The setup flow the app renders for this connector, by its own
    /// declaration: the connector never ships code, so this names a flow
    /// compiled into the web app (see `apps/web/src/connectors/`).
    ///
    /// A connector that needs no step of its own declares [`GENERIC_FLOW`].
    /// A flow the app does not know is reported plainly instead of guessed.
    /// Keep it stable, lowercase and hyphenated.
    pub setup_flow: &'static str,
    pub stability: Stability,
}

/// The setup flow every connector can declare: the fields of its manifest,
/// nothing more.
pub const GENERIC_FLOW: &str = "generic";

/// What the connector can fetch. Start from [`Capabilities::none`] and add
/// what you support (more capabilities may be added later).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct Capabilities {
    pub accounts: bool,
    pub transactions: bool,
    pub positions: bool,
    pub quotes: bool,
    /// Can log in again with the stored password, without the user, on a
    /// device the bank already trusts (ADR-0005). Only then may the app,
    /// for a connection whose owner opted in, give a scheduled sync a
    /// [`LoginContext::unattended_relogin`] context. Declaring it is a
    /// promise checked in review: the connector reads the bank's next step
    /// with unmarked requests only, stops before the password when anything
    /// but the password is announced, and sends the password at most once.
    pub unattended_relogin: bool,
}

impl Capabilities {
    pub fn none() -> Self {
        Self::default()
    }

    pub fn with_accounts(mut self) -> Self {
        self.accounts = true;
        self
    }

    pub fn with_transactions(mut self) -> Self {
        self.transactions = true;
        self
    }

    pub fn with_positions(mut self) -> Self {
        self.positions = true;
        self
    }

    pub fn with_quotes(mut self) -> Self {
        self.quotes = true;
        self
    }

    /// Declares [`Capabilities::unattended_relogin`].
    pub fn with_unattended_relogin(mut self) -> Self {
        self.unattended_relogin = true;
        self
    }
}

/// What the app hands a connector when it builds one instance for one bank
/// connection: its own [`HttpClient`] (with that connection's rate limiter),
/// a [`BrowserClient`] if the browser helper is available, a [`WsClient`] for
/// banks that stream over WebSocket, the [`Clock`], and a [`RequestSigner`]
/// when the connection declared a signing key.
#[derive(Clone)]
#[non_exhaustive]
pub struct ConnectorEnv {
    pub http: HttpClient,
    pub browser: Option<BrowserClient>,
    pub ws: Option<WsClient>,
    pub clock: Clock,
    /// Signs request material (a JWT, typically). The app opens it for every
    /// sync, unattended ones included: signing triggers no 2FA.
    signer: Option<Arc<dyn RequestSigner>>,
}

impl ConnectorEnv {
    pub fn new(http: HttpClient, clock: Clock) -> Self {
        Self {
            http,
            browser: None,
            ws: None,
            clock,
            signer: None,
        }
    }

    pub fn with_browser(mut self, browser: BrowserClient) -> Self {
        self.browser = Some(browser);
        self
    }

    pub fn with_ws(mut self, ws: WsClient) -> Self {
        self.ws = Some(ws);
        self
    }

    /// The connection's signing key, when its manifest declares one.
    pub fn with_signer(mut self, signer: Arc<dyn RequestSigner>) -> Self {
        self.signer = Some(signer);
        self
    }

    /// The signer, or `None` when the connection has no signing key. A
    /// connector that needs one uses [`ConnectorError::broken`] when it is
    /// missing.
    pub fn signer(&self) -> Option<&Arc<dyn RequestSigner>> {
        self.signer.as_ref()
    }
}

/// What one input of the "add a bank" form holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum CredentialKind {
    /// A plain value the bank shows back (a login, say).
    Text,
    /// A password, a code, a recovery key: masked, never echoed.
    Secret,
    /// A numeric code typed on a keypad (a bank's six-digit code, say):
    /// masked, never echoed, and checked to hold digits only.
    Digits,
    /// A private key (PKCS#8 PEM) the app turns into a
    /// [`RequestSigner`](crate::signing::RequestSigner). It is opened for
    /// unattended syncs too, and never handed to the connector as text.
    SigningKey,
}

impl CredentialKind {
    /// Whether what the user types must be masked.
    pub fn is_secret(self) -> bool {
        !matches!(self, Self::Text)
    }
}

/// Length bounds the app checks on a field's value before it seals it.
///
/// They describe what the bank accepts, not what the form shows: a field with
/// no bound accepts any length. The intake refuses a value that does not fit
/// with `invalid_credential`, and nothing malformed is ever sealed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct FieldConstraints {
    /// The value must hold exactly this many characters.
    pub exact_length: Option<usize>,
    /// The value must hold at least this many characters.
    pub min_length: Option<usize>,
    /// The value must hold at most this many characters.
    pub max_length: Option<usize>,
}

impl FieldConstraints {
    /// No bound at all.
    pub const fn any() -> Self {
        Self {
            exact_length: None,
            min_length: None,
            max_length: None,
        }
    }

    /// Exactly `length` characters.
    pub const fn exact(length: usize) -> Self {
        Self {
            exact_length: Some(length),
            min_length: None,
            max_length: None,
        }
    }

    /// Between `min` and `max` characters, inclusive.
    pub const fn between(min: usize, max: usize) -> Self {
        debug_assert!(min <= max, "FieldConstraints::between needs min <= max");
        Self {
            exact_length: None,
            min_length: Some(min),
            max_length: Some(max),
        }
    }

    /// Whether `value` fits the declared bounds.
    pub fn accepts(&self, value: &str) -> bool {
        let length = value.chars().count();
        self.exact_length.is_none_or(|exact| length == exact)
            && self.min_length.is_none_or(|min| length >= min)
            && self.max_length.is_none_or(|max| length <= max)
    }
}

/// One input of the "add a bank" form.
///
/// Build it with a constructor ([`CredentialField::text`],
/// [`CredentialField::secret`], [`CredentialField::digits`],
/// [`CredentialField::signing_key`]) and refine it with
/// [`CredentialField::optional`] or [`CredentialField::constraints`]. The
/// server checks every declaration before sealing what the member sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CredentialField {
    /// Key in the [`CredentialSet`].
    pub name: &'static str,
    /// English label; the app translates known names.
    pub label: &'static str,
    pub kind: CredentialKind,
    /// Whether the member must fill it. An optional field left blank is
    /// dropped before the credential is sealed.
    pub required: bool,
    /// Length bounds and format the value must satisfy.
    pub constraints: FieldConstraints,
}

impl CredentialField {
    /// A plain value the bank shows back.
    pub const fn text(name: &'static str, label: &'static str) -> Self {
        Self::new(name, label, CredentialKind::Text, FieldConstraints::any())
    }

    /// A masked single-line value: a password, a code, a recovery key.
    pub const fn secret(name: &'static str, label: &'static str) -> Self {
        Self::new(name, label, CredentialKind::Secret, FieldConstraints::any())
    }

    /// A masked numeric code of exactly `length` digits, entered on a keypad.
    pub const fn digits(name: &'static str, label: &'static str, length: usize) -> Self {
        debug_assert!(
            length > 0,
            "a digits field needs at least one digit in its length"
        );
        Self::new(
            name,
            label,
            CredentialKind::Digits,
            FieldConstraints::exact(length),
        )
    }

    /// A private key (PKCS#8 PEM), never handed to the connector as text.
    pub const fn signing_key(name: &'static str, label: &'static str) -> Self {
        Self::new(
            name,
            label,
            CredentialKind::SigningKey,
            FieldConstraints::any(),
        )
    }

    /// The member may leave this field blank.
    pub const fn optional(self) -> Self {
        Self {
            required: false,
            ..self
        }
    }

    /// Bounds the value must satisfy, replacing the defaults.
    pub const fn constraints(self, constraints: FieldConstraints) -> Self {
        Self {
            constraints,
            ..self
        }
    }

    const fn new(
        name: &'static str,
        label: &'static str,
        kind: CredentialKind,
        constraints: FieldConstraints,
    ) -> Self {
        Self {
            name,
            label,
            kind,
            required: true,
            constraints,
        }
    }

    /// Whether `value` satisfies this field's format and bounds: digits only
    /// for a [`CredentialKind::Digits`] field, then its length.
    pub fn accepts(&self, value: &str) -> bool {
        let digits_ok =
            self.kind != CredentialKind::Digits || value.bytes().all(|byte| byte.is_ascii_digit());
        digits_ok && self.constraints.accepts(value)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Stability {
    /// Not implemented yet: must not be offered to users.
    Planned,
    /// Works, but the bank may break it at any time. Every new direct
    /// connector starts here.
    Experimental,
    Stable,
}

/// Connector failures. `Debug`/`Display` never contain secrets or personal
/// data: keep `detail` and network messages generic. More variants may be
/// added: match with a wildcard arm.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ConnectorError {
    /// Wrong credentials.
    AuthFailed,
    /// The bank refused the code the user typed.
    OtpRejected,
    /// The user dismissed the challenge.
    ChallengeCancelled,
    /// The user did not answer the challenge in time.
    ChallengeTimeout,
    /// A redirect came back to the wrong URL, without the expected `state`,
    /// or without a required parameter. `reason` holds no secret.
    CallbackRejected {
        reason: String,
    },
    SessionExpired,
    /// Strong auth needed; in Unattended mode: stop, send nothing.
    ScaRequired,
    RateLimited {
        retry_after: Option<Duration>,
    },
    /// The bank changed something; no personal data in `detail`.
    Broken {
        detail: String,
    },
    Unsupported,
    Network(String),
}

impl ConnectorError {
    /// Shorthand for [`ConnectorError::Broken`].
    pub fn broken(detail: impl Into<String>) -> Self {
        Self::Broken {
            detail: detail.into(),
        }
    }
}

impl fmt::Display for ConnectorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AuthFailed => f.write_str("authentication failed"),
            Self::OtpRejected => f.write_str("the bank rejected the code"),
            Self::ChallengeCancelled => f.write_str("the user cancelled the challenge"),
            Self::ChallengeTimeout => f.write_str("the user did not answer the challenge in time"),
            Self::CallbackRejected { reason } => write!(f, "redirect callback rejected: {reason}"),
            Self::SessionExpired => f.write_str("session expired"),
            Self::ScaRequired => f.write_str("strong customer authentication required"),
            Self::RateLimited {
                retry_after: Some(d),
            } => write!(f, "rate limited (retry after {}s)", d.as_secs()),
            Self::RateLimited { retry_after: None } => f.write_str("rate limited"),
            Self::Broken { detail } => write!(f, "connector broken: {detail}"),
            Self::Unsupported => f.write_str("not supported by this connector"),
            Self::Network(msg) => write!(f, "network error: {msg}"),
        }
    }
}

impl std::error::Error for ConnectorError {}

impl From<InteractionError> for ConnectorError {
    fn from(err: InteractionError) -> Self {
        match err {
            InteractionError::Cancelled => Self::ChallengeCancelled,
            InteractionError::Timeout => Self::ChallengeTimeout,
        }
    }
}

/// What [`BankConnector::login`] returns: the connector's opaque session, and
/// what the app must know about it without reading the connector's format.
///
/// No `Debug`: it holds the session.
pub struct LoginOutcome {
    /// Cookies, tokens, session ids: whatever the next sync needs. The app
    /// seals it as is.
    pub session: SessionBlob,
    /// When the saved session stops working, when the bank announces it.
    /// `None` means "until the bank refuses": the app then only learns it
    /// from [`ConnectorError::SessionExpired`] on a later sync.
    pub valid_until: Option<DateTime<Utc>>,
}

impl LoginOutcome {
    /// A session whose expiry the bank did not announce.
    pub fn new(session: SessionBlob) -> Self {
        Self {
            session,
            valid_until: None,
        }
    }

    /// The same session, with the expiry the bank announced. A connector that
    /// reuses a saved session must state it again: the app never decodes the
    /// session blob.
    pub fn with_valid_until(mut self, at: DateTime<Utc>) -> Self {
        self.valid_until = Some(at);
        self
    }
}

/// A bank an aggregator can request consent from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Aspsp {
    /// The name the bank must be given exactly: regional brands are distinct.
    pub name: String,
    /// ISO 3166-1 alpha-2 country code, uppercase.
    pub country: String,
}

#[async_trait]
pub trait BankConnector: Send + Sync {
    /// id, capabilities {accounts, transactions, positions, quotes},
    /// credential fields, stability.
    fn manifest(&self) -> ConnectorManifest;

    /// `prev` is the last saved session, if any. The credentials are in
    /// `ctx` (Interactive mode only: [`LoginContext::credentials`] is `None`
    /// when unattended, so a password login cannot even start).
    ///
    /// When `ctx` is Unattended, only reuse `prev`. If strong auth would be
    /// needed, return [`ConnectorError::ScaRequired`] before sending anything
    /// to the bank that could trigger an OTP. Ask the user with
    /// [`LoginContext::challenge`], and send OTP-triggering requests (marked
    /// [`crate::http::HttpRequest::triggers_sca`]) with [`LoginContext::send`].
    ///
    /// A connector declaring [`Capabilities::unattended_relogin`] may get an
    /// unattended re-login context ([`LoginContext::is_relogin`]), which also
    /// holds the identifier and password: when `prev` no longer works and it
    /// still carries the device identity the bank trusts, read the bank's next
    /// step with unmarked requests, call
    /// [`LoginContext::record_password_only_step`] only if it is the password
    /// alone (else return `ScaRequired`), send the one marked password submit
    /// through [`LoginContext::send`], then
    /// [`LoginContext::record_password_accepted`] on a recognised success.
    ///
    /// What authenticates a request without the user (a private key, say) is
    /// not a credential: it travels in [`ConnectorEnv::signer`], which is set
    /// in both modes.
    async fn login(
        &self,
        ctx: &LoginContext<'_>,
        prev: Option<SessionBlob>,
    ) -> Result<LoginOutcome, ConnectorError>;

    async fn accounts(&self, s: &SessionBlob) -> Result<Vec<RemoteAccount>, ConnectorError>;

    /// `since` is always the start of a full booking day.
    async fn transactions(
        &self,
        s: &SessionBlob,
        account: &RemoteAccountId,
        since: NaiveDate,
    ) -> Result<Vec<RemoteTransaction>, ConnectorError>;

    /// Default: Err(Unsupported).
    async fn positions(
        &self,
        _s: &SessionBlob,
        _account: &RemoteAccountId,
    ) -> Result<Vec<RemotePosition>, ConnectorError> {
        Err(ConnectorError::Unsupported)
    }

    /// Current prices of the instruments held in `account`. A snapshot, not
    /// history: the engine keeps the latest quote per instrument.
    ///
    /// Default: Err(Unsupported).
    async fn quotes(
        &self,
        _s: &SessionBlob,
        _account: &RemoteAccountId,
    ) -> Result<Vec<RemoteQuote>, ConnectorError> {
        Err(ConnectorError::Unsupported)
    }

    /// The banks this connector can request consent from, when it can list
    /// them without a saved session. `credentials` holds the submitted form
    /// fields except signing keys (those travel in [`ConnectorEnv::signer`]).
    /// Default: Err(Unsupported).
    async fn aspsps(
        &self,
        _credentials: &CredentialSet,
        _country: Option<&str>,
    ) -> Result<Vec<Aspsp>, ConnectorError> {
        Err(ConnectorError::Unsupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_display_without_data() {
        assert_eq!(
            ConnectorError::RateLimited {
                retry_after: Some(Duration::from_secs(30))
            }
            .to_string(),
            "rate limited (retry after 30s)"
        );
        assert_eq!(
            ConnectorError::from(InteractionError::Timeout),
            ConnectorError::ChallengeTimeout
        );
        assert_eq!(
            ConnectorError::from(InteractionError::Cancelled),
            ConnectorError::ChallengeCancelled
        );
    }

    // `BankConnector` must stay dyn-compatible: the registry boxes connectors.
    #[allow(dead_code)]
    fn assert_dyn_compatible(_: &dyn BankConnector) {}

    #[test]
    fn a_field_no_value_could_satisfy_is_refused_in_debug() {
        assert!(std::panic::catch_unwind(|| FieldConstraints::between(5, 4)).is_err());
        assert!(std::panic::catch_unwind(|| CredentialField::digits("code", "Code", 0)).is_err());
        // The valid forms still build.
        assert!(FieldConstraints::between(1, 1).accepts("a"));
        assert!(CredentialField::digits("code", "Code", 6).accepts("123456"));
    }
}
