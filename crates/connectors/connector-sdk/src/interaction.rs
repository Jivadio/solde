// SPDX-License-Identifier: AGPL-3.0-or-later
//! Two-factor / strong customer authentication (SCA), enforced by type.
//!
//! Hard rule: scheduled, background and MCP-triggered syncs run in
//! [`InteractionMode::Unattended`] and must never trigger an OTP, SMS or app
//! notification. Only a sync started by the connection owner runs in
//! [`InteractionMode::Interactive`].
//!
//! A connector never sees the app's [`Interaction`] directly: `login` gets a
//! [`LoginContext`], built by the app with [`LoginContext::interactive`] or
//! [`LoginContext::unattended`]. In Unattended mode it holds no interaction
//! and NO credentials, so a connector cannot start a password login (the
//! usual OTP trigger), [`LoginContext::challenge`] can only refuse, and
//! [`LoginContext::send`] refuses requests marked
//! [`HttpRequest::triggers_sca`] before they leave the machine. The plain
//! [`HttpClient::send`] refuses marked requests outright, so marking one
//! forces it through the context.
//!
//! A third kind, [`LoginContext::unattended_relogin`] (ADR-0005), lets a
//! scheduled sync of a connector that declares
//! [`crate::Capabilities::unattended_relogin`], on a connection whose owner
//! opted in, log in again with its password on a device the bank already
//! trusts. It is still unattended (no interaction, no challenge, no
//! redirect): it only adds the identifier and password, and lets exactly one
//! marked request through, the password submit, once the connector recorded
//! that the bank announced the password alone
//! ([`LoginContext::record_password_only_step`]) and the app committed its
//! write-ahead marker ([`ReloginLedger`]).

use std::fmt;
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use zeroize::Zeroizing;

use std::collections::BTreeMap;

use crate::connector::ConnectorError;
use crate::http::{HttpClient, HttpRequest, HttpResponse, Url, redact_path};
use crate::secret::{CredentialSet, SecretString};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InteractionMode {
    /// A user clicked "sync now": challenges (SMS, app validation) are allowed.
    Interactive,
    /// Scheduled or MCP-triggered sync: reuse the session only. Never trigger an OTP.
    Unattended,
}

/// Something the connector needs the user to do. Labels are short English
/// strings; the app may translate known ones. More kinds may be added later:
/// match with a wildcard arm.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Challenge {
    /// "Code received by SMS". Answer: [`ChallengeResponse::Code`].
    Otp { label: String },
    /// "Confirm in your bank app"; resolves when the user taps "done".
    /// Answer: [`ChallengeResponse::Validated`].
    AppValidation { label: String },
    /// Pick one of `options`. Answer: [`ChallengeResponse::Chosen`].
    Choice { label: String, options: Vec<String> },
    /// The bank's shuffled keypad, as the login page shows it. The user taps
    /// their digits in Solde; the answer carries the **clicked positions**,
    /// never the digits, because the bank maps positions back with the
    /// per-load keypad. Answer: [`ChallengeResponse::Positions`].
    Keypad {
        label: String,
        /// The ten key labels (each one digit), in on-screen order.
        keys: Vec<String>,
        /// How many columns the page lays the keys out in.
        columns: u32,
    },
    /// Open `url` (a bank or aggregator consent page) in the user's browser;
    /// resolves when the bank redirects back to the app's callback. Answer:
    /// [`ChallengeResponse::Redirected`]. Build `url` with the callback URL
    /// and `state` of [`LoginContext::redirect_target`], then check the
    /// answer with [`LoginContext::verify_callback`].
    Redirect { label: String, url: String },
}

/// The user's answer. Holds secrets (a code, a callback URL carrying an
/// authorization code), so it has no `Debug` or `Clone`.
#[non_exhaustive]
pub enum ChallengeResponse {
    /// Answer to [`Challenge::Otp`].
    Code(SecretString),
    /// Answer to [`Challenge::AppValidation`]: the user says they confirmed.
    Validated,
    /// Answer to [`Challenge::Choice`]: index into `options`.
    Chosen(usize),
    /// Answer to [`Challenge::Keypad`]: the clicked positions, in order. Each
    /// one is an index into the keypad (0-9); together with the labels they
    /// reveal the code, so they are zeroized when dropped and never logged.
    Positions(Zeroizing<Vec<u8>>),
    /// Answer to [`Challenge::Redirect`]: the full callback URL the bank
    /// redirected to (query included).
    Redirected { callback_url: SecretString },
}

/// Why the app could not get an answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum InteractionError {
    /// The user dismissed the challenge.
    Cancelled,
    /// The user did not answer in time.
    Timeout,
}

impl fmt::Display for InteractionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Cancelled => "the user cancelled the challenge",
            Self::Timeout => "the user did not answer the challenge in time",
        })
    }
}

impl std::error::Error for InteractionError {}

/// Implemented by the app (web modal, desktop dialog) to show a challenge to
/// the connection owner and wait for the answer.
#[async_trait]
pub trait Interaction: Send + Sync {
    async fn challenge(&self, c: Challenge) -> Result<ChallengeResponse, InteractionError>;
}

/// Implemented by the app for an unattended re-login (ADR-0005 § 2): it
/// commits the job's write-ahead markers, fenced by the job's lease, outside
/// the run's own store transaction.
///
/// An error means the marker is not committed: the context then refuses the
/// password submit (nothing is sent), or the connector stops before using the
/// session the submit opened. The error is what the connector returns.
#[async_trait]
pub trait ReloginLedger: Send + Sync {
    /// Commits "password sent" on the job, before the submit leaves.
    async fn password_sent(&self) -> Result<(), ConnectorError>;

    /// Commits "accepted" on the job, once the connector recognised the
    /// bank's answer to the submit as a success.
    async fn password_accepted(&self) -> Result<(), ConnectorError>;
}

/// The state of an unattended re-login: its ledger, and the one password
/// submit it may let through.
struct Relogin<'a> {
    ledger: &'a dyn ReloginLedger,
    /// The connector recorded that the bank announced the password alone.
    password_only: AtomicBool,
    /// The one password submit was claimed: the budget is spent, even when
    /// its marker could not be committed and nothing left.
    submitted: AtomicBool,
    /// The marker was committed and the submit handed to the client.
    dispatched: AtomicBool,
    /// The app committed "accepted".
    accepted: AtomicBool,
}

/// What `login` gets: the mode, and in Interactive mode a way to ask the user.
pub struct LoginContext<'a> {
    mode: InteractionMode,
    io: Option<&'a dyn Interaction>,
    credentials: Option<CredentialSet>,
    redirect: Option<RedirectTarget>,
    relogin: Option<Relogin<'a>>,
    timeout: Duration,
    challenge_attempts: AtomicUsize,
    refused_requests: AtomicUsize,
    sca_requests_sent: AtomicUsize,
}

impl<'a> LoginContext<'a> {
    /// How long the user has to answer by default.
    pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5 * 60);

    /// A sync the connection owner started: challenges go to `io`, and the
    /// connection's credentials are available (wiped when the context drops).
    pub fn interactive(io: &'a dyn Interaction, credentials: CredentialSet) -> Self {
        Self {
            mode: InteractionMode::Interactive,
            io: Some(io),
            credentials: Some(credentials),
            redirect: None,
            relogin: None,
            timeout: Self::DEFAULT_TIMEOUT,
            challenge_attempts: AtomicUsize::new(0),
            refused_requests: AtomicUsize::new(0),
            sca_requests_sent: AtomicUsize::new(0),
        }
    }

    /// A scheduled, background or MCP sync: no interaction and no
    /// credentials exist; only the saved session can be reused.
    pub fn unattended() -> LoginContext<'static> {
        LoginContext {
            mode: InteractionMode::Unattended,
            io: None,
            credentials: None,
            redirect: None,
            relogin: None,
            timeout: Self::DEFAULT_TIMEOUT,
            challenge_attempts: AtomicUsize::new(0),
            refused_requests: AtomicUsize::new(0),
            sca_requests_sent: AtomicUsize::new(0),
        }
    }

    /// An unattended re-login (ADR-0005): a scheduled sync of a connector
    /// that declares [`crate::Capabilities::unattended_relogin`], on a
    /// connection whose owner opted in. The app builds it only then.
    ///
    /// It is unattended in every other respect: [`LoginContext::challenge`]
    /// refuses, there is no redirect target, and marked requests are refused,
    /// except ONE password submit, let through only after the connector
    /// called [`LoginContext::record_password_only_step`] and `ledger`
    /// committed "password sent". `credentials` holds the identifier and the
    /// password only.
    pub fn unattended_relogin(credentials: CredentialSet, ledger: &'a dyn ReloginLedger) -> Self {
        Self {
            mode: InteractionMode::Unattended,
            io: None,
            credentials: Some(credentials),
            redirect: None,
            relogin: Some(Relogin {
                ledger,
                password_only: AtomicBool::new(false),
                submitted: AtomicBool::new(false),
                dispatched: AtomicBool::new(false),
                accepted: AtomicBool::new(false),
            }),
            timeout: Self::DEFAULT_TIMEOUT,
            challenge_attempts: AtomicUsize::new(0),
            refused_requests: AtomicUsize::new(0),
            sca_requests_sent: AtomicUsize::new(0),
        }
    }

    /// Where a [`Challenge::Redirect`] must come back to, for this job. Set by
    /// the app on an interactive context; ignored in Unattended mode (no
    /// redirect can happen without the user).
    pub fn with_redirect_target(mut self, target: RedirectTarget) -> Self {
        if self.mode == InteractionMode::Interactive {
            self.redirect = Some(target);
        }
        self
    }

    /// The app's callback URL and single-use `state` for a redirect flow.
    /// Always `None` in Unattended mode.
    pub fn redirect_target(&self) -> Option<&RedirectTarget> {
        self.redirect.as_ref()
    }

    /// Checks the URL a [`ChallengeResponse::Redirected`] returned: same
    /// scheme, host, port and path as the redirect target's callback, and a
    /// `state` parameter equal to the target's (compared in constant time).
    /// Returns the callback's query parameters (e.g. `code`).
    pub fn verify_callback(
        &self,
        callback_url: &SecretString,
    ) -> Result<CallbackParams, ConnectorError> {
        let Some(target) = &self.redirect else {
            return Err(ConnectorError::CallbackRejected {
                reason: "no redirect target for this login".to_owned(),
            });
        };
        target.verify(callback_url)
    }

    /// How long the user has to answer a challenge.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn mode(&self) -> InteractionMode {
        self.mode
    }

    /// True for an unattended re-login too: nobody can answer anything.
    pub fn is_unattended(&self) -> bool {
        self.mode == InteractionMode::Unattended
    }

    /// Whether this is an unattended re-login context
    /// ([`LoginContext::unattended_relogin`]).
    pub fn is_relogin(&self) -> bool {
        self.relogin.is_some()
    }

    /// The connection's credentials: `Some` in Interactive mode, and in an
    /// unattended re-login (the identifier and password only). `None` in a
    /// plain unattended context.
    pub fn credentials(&self) -> Option<&CredentialSet> {
        self.credentials.as_ref()
    }

    /// Records that the bank announced the password alone as the next step,
    /// read through requests NOT marked [`HttpRequest::triggers_sca`].
    /// Call it only then: it is what lets the one password submit through.
    /// Does nothing outside a re-login context.
    pub fn record_password_only_step(&self) {
        if let Some(relogin) = &self.relogin {
            relogin.password_only.store(true, Ordering::SeqCst);
        }
    }

    /// Records that the bank accepted the password submit: the app commits
    /// "accepted" on the job. Call it as soon as the connector recognises the
    /// answer as a success, before any other request. An error (no submit
    /// went out, not a re-login, or the marker could not be committed) means
    /// the connector must stop and return it.
    pub async fn record_password_accepted(&self) -> Result<(), ConnectorError> {
        let Some(relogin) = &self.relogin else {
            return Err(ConnectorError::broken("not an unattended re-login"));
        };
        if !relogin.dispatched.load(Ordering::SeqCst) {
            return Err(ConnectorError::broken("no password submit was sent"));
        }
        relogin.ledger.password_accepted().await?;
        relogin.accepted.store(true, Ordering::SeqCst);
        Ok(())
    }

    /// Whether this re-login let its password submit through (its marker
    /// committed, the request handed to the client).
    pub fn relogin_password_sent(&self) -> bool {
        self.relogin
            .as_ref()
            .is_some_and(|relogin| relogin.dispatched.load(Ordering::SeqCst))
    }

    /// Whether this re-login's submit was accepted and its marker committed.
    pub fn relogin_accepted(&self) -> bool {
        self.relogin
            .as_ref()
            .is_some_and(|relogin| relogin.accepted.load(Ordering::SeqCst))
    }

    /// Like [`LoginContext::credentials`], but `None` is
    /// [`ConnectorError::ScaRequired`]: without the user, a fresh login is
    /// not possible.
    pub fn credentials_required(&self) -> Result<&CredentialSet, ConnectorError> {
        self.credentials().ok_or(ConnectorError::ScaRequired)
    }

    /// Asks the user. Unattended: [`ConnectorError::ScaRequired`], always.
    /// Interactive: the answer, or [`ConnectorError::ChallengeCancelled`] /
    /// [`ConnectorError::ChallengeTimeout`].
    pub async fn challenge(&self, c: Challenge) -> Result<ChallengeResponse, ConnectorError> {
        self.challenge_attempts.fetch_add(1, Ordering::SeqCst);
        let Some(io) = self.io else {
            return Err(ConnectorError::ScaRequired);
        };
        match tokio::time::timeout(self.timeout, io.challenge(c)).await {
            Ok(answer) => answer.map_err(ConnectorError::from),
            Err(_) => Err(ConnectorError::ChallengeTimeout),
        }
    }

    /// Like [`LoginContext::challenge`], but the connector may detect the
    /// action itself: `confirmed` is polled while the challenge waits, and
    /// when it resolves `Ok(())` the challenge is withdrawn (the app is told
    /// it expired) and `Ok(None)` is returned. An `Err` means the connector
    /// gave up (the login process expired, say): the challenge is withdrawn
    /// and the error is returned.
    ///
    /// A bank that confirms a login out of band (an in-app approval, say)
    /// does not need the user to press anything in Solde: the connector polls
    /// the bank and the dialog closes by itself. `confirmed` must resolve only
    /// once the bank really confirmed (or on a fatal error), and should bound
    /// its own attempts; the challenge's own timeout bounds the wait anyway.
    pub async fn challenge_or_confirm<F>(
        &self,
        c: Challenge,
        confirmed: F,
    ) -> Result<Option<ChallengeResponse>, ConnectorError>
    where
        F: Future<Output = Result<(), ConnectorError>>,
    {
        let mut wait = std::pin::pin!(self.challenge(c));
        let mut confirmed = std::pin::pin!(confirmed);
        tokio::select! {
            // The user's answer wins when both are ready in the same round.
            biased;
            answer = &mut wait => answer.map(Some),
            result = &mut confirmed => result.map(|()| None),
        }
    }

    /// Sends `req` with `http`. A request marked
    /// [`HttpRequest::triggers_sca`] is refused in Unattended mode with
    /// [`ConnectorError::ScaRequired`], and nothing is sent.
    ///
    /// In an unattended re-login, the one exception is the password submit:
    /// the first marked request after [`LoginContext::record_password_only_step`]
    /// goes out once the ledger committed "password sent" (if it cannot, the
    /// request is refused with the ledger's error and nothing is sent). Every
    /// other marked request, before or after it, is refused.
    pub async fn send(
        &self,
        http: &HttpClient,
        req: HttpRequest,
    ) -> Result<HttpResponse, ConnectorError> {
        if req.is_sca_trigger() {
            if let Some(relogin) = &self.relogin {
                let allowed = relogin.password_only.load(Ordering::SeqCst)
                    && relogin
                        .submitted
                        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                        .is_ok();
                if !allowed {
                    return Err(self.refuse(&req));
                }
                // Write-ahead: the marker is committed before the submit
                // leaves, so a crash or a lost lease can never send it twice.
                relogin.ledger.password_sent().await?;
                relogin.dispatched.store(true, Ordering::SeqCst);
            } else if self.is_unattended() {
                return Err(self.refuse(&req));
            }
            self.sca_requests_sent.fetch_add(1, Ordering::SeqCst);
        }
        http.send_checked(req).await
    }

    /// Counts and logs a refused marked request.
    fn refuse(&self, req: &HttpRequest) -> ConnectorError {
        self.refused_requests.fetch_add(1, Ordering::SeqCst);
        tracing::warn!(
            method = %req.method(),
            path = %redact_path(req.url().path()),
            "refused an SCA-triggering request in unattended mode"
        );
        ConnectorError::ScaRequired
    }

    /// How many times the connector called [`LoginContext::challenge`].
    pub fn challenge_attempts(&self) -> usize {
        self.challenge_attempts.load(Ordering::SeqCst)
    }

    /// How many SCA-triggering requests were refused (Unattended only).
    pub fn refused_requests(&self) -> usize {
        self.refused_requests.load(Ordering::SeqCst)
    }

    /// How many SCA-triggering requests this context let through to the
    /// HTTP client. A request refused in Unattended mode is not counted.
    ///
    /// This counts dispatches, not confirmations: a request that fails in
    /// transport after being handed to the client is counted too. Together
    /// with a fixture scripted to answer, it tells how many OTPs a login
    /// tried to trigger (typically one password login per fresh login).
    pub fn sca_requests_sent(&self) -> usize {
        self.sca_requests_sent.load(Ordering::SeqCst)
    }
}

/// Where a redirect-based consent must come back: the app's callback URL and
/// a single-use, unguessable `state`, created by the app for one sync job.
#[non_exhaustive]
pub struct RedirectTarget {
    pub callback_url: Url,
    pub state: SecretString,
}

impl RedirectTarget {
    pub fn new(callback_url: Url, state: SecretString) -> Self {
        Self {
            callback_url,
            state,
        }
    }

    fn verify(&self, returned: &SecretString) -> Result<CallbackParams, ConnectorError> {
        let reject = |reason: &str| ConnectorError::CallbackRejected {
            reason: reason.to_owned(),
        };
        let url = Url::parse(returned.expose()).map_err(|_| reject("not a URL"))?;
        let expected = &self.callback_url;
        if url.scheme() != expected.scheme()
            || url.host_str() != expected.host_str()
            || url.port_or_known_default() != expected.port_or_known_default()
            || url.path() != expected.path()
        {
            return Err(reject("not the expected callback URL"));
        }
        let mut params = BTreeMap::new();
        for (key, value) in url.query_pairs() {
            if params.contains_key(key.as_ref()) {
                return Err(reject("duplicate query parameter"));
            }
            params.insert(key.into_owned(), SecretString::new(value.into_owned()));
        }
        match params.get("state") {
            Some(state) if constant_time_eq(state.expose(), self.state.expose()) => {}
            Some(_) => return Err(reject("state mismatch")),
            None => return Err(reject("missing state")),
        }
        Ok(CallbackParams { params })
    }
}

/// Query parameters of a verified callback. Values may be secrets (an
/// authorization code): no `Debug`, no `Clone`.
pub struct CallbackParams {
    params: BTreeMap<String, SecretString>,
}

impl CallbackParams {
    /// Reads one parameter (e.g. `"code"`). Never log the result.
    pub fn expose(&self, name: &str) -> Option<&str> {
        self.params.get(name).map(SecretString::expose)
    }

    /// Like [`CallbackParams::expose`], but a missing parameter is a
    /// [`ConnectorError::CallbackRejected`].
    pub fn expose_required(&self, name: &str) -> Result<&str, ConnectorError> {
        self.expose(name)
            .ok_or_else(|| ConnectorError::CallbackRejected {
                reason: format!("missing `{name}` parameter"),
            })
    }
}

/// Compares in time independent of where the inputs first differ (the length
/// is not secret).
fn constant_time_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{FixtureSet, Url};

    struct Never;

    #[async_trait]
    impl Interaction for Never {
        async fn challenge(&self, _c: Challenge) -> Result<ChallengeResponse, InteractionError> {
            std::future::pending().await
        }
    }

    struct Answers(Result<(), InteractionError>);

    #[async_trait]
    impl Interaction for Answers {
        async fn challenge(&self, _c: Challenge) -> Result<ChallengeResponse, InteractionError> {
            self.0.map(|()| ChallengeResponse::Validated)
        }
    }

    fn otp() -> Challenge {
        Challenge::Otp {
            label: "Code received by SMS".to_owned(),
        }
    }

    #[tokio::test]
    async fn a_challenge_can_be_withdrawn_when_the_bank_confirms_it() {
        // The bank confirms first: no answer is needed, and the challenge is
        // dropped (the app is told it expired).
        let ctx = LoginContext::interactive(&Never, CredentialSet::new());
        let outcome = ctx
            .challenge_or_confirm(otp(), std::future::ready(Ok(())))
            .await
            .expect("no error");
        assert!(outcome.is_none());
        assert_eq!(ctx.challenge_attempts(), 1);

        // A fatal detection error ends the challenge with that error.
        let ctx = LoginContext::interactive(&Never, CredentialSet::new());
        assert!(matches!(
            ctx.challenge_or_confirm(
                otp(),
                std::future::ready(Err(ConnectorError::SessionExpired))
            )
            .await,
            Err(ConnectorError::SessionExpired)
        ));

        // The user answers first: it wins, even when confirmation is ready.
        let io = Answers(Ok(()));
        let ctx = LoginContext::interactive(&io, CredentialSet::new());
        let outcome = ctx
            .challenge_or_confirm(otp(), std::future::ready(Ok(())))
            .await
            .expect("no error");
        assert!(matches!(outcome, Some(ChallengeResponse::Validated)));
    }

    #[tokio::test]
    async fn unattended_always_refuses() {
        let ctx = LoginContext::unattended();
        assert!(matches!(
            ctx.challenge(otp()).await,
            Err(ConnectorError::ScaRequired)
        ));
        assert_eq!(ctx.challenge_attempts(), 1);
        let io = Answers(Ok(()));
        let ctx = LoginContext::interactive(&io, CredentialSet::new());
        assert!(matches!(
            ctx.challenge(otp()).await,
            Ok(ChallengeResponse::Validated)
        ));
    }

    #[test]
    fn credentials_only_when_interactive() {
        let io = Answers(Ok(()));
        let ctx = LoginContext::interactive(&io, CredentialSet::new().with("password", "x"));
        assert_eq!(
            ctx.credentials_required().unwrap().expose("password"),
            Some("x")
        );
        let ctx = LoginContext::unattended();
        assert!(ctx.credentials().is_none());
        assert!(matches!(
            ctx.credentials_required(),
            Err(ConnectorError::ScaRequired)
        ));
    }

    #[test]
    fn constant_time_compare() {
        assert!(constant_time_eq("abc", "abc"));
        assert!(!constant_time_eq("abc", "abd"));
        assert!(!constant_time_eq("abc", "abcd"));
    }

    #[test]
    fn unattended_has_no_redirect_target() {
        let target = RedirectTarget::new(
            Url::parse("https://app.invalid/cb").unwrap(),
            SecretString::new("s"),
        );
        let ctx = LoginContext::unattended().with_redirect_target(target);
        assert!(ctx.redirect_target().is_none());
        assert!(matches!(
            ctx.verify_callback(&SecretString::new("https://app.invalid/cb?state=s")),
            Err(ConnectorError::CallbackRejected { .. })
        ));
    }

    #[tokio::test]
    async fn challenge_errors() {
        let io = Never;
        let ctx = LoginContext::interactive(&io, CredentialSet::new())
            .with_timeout(Duration::from_millis(10));
        assert!(matches!(
            ctx.challenge(otp()).await,
            Err(ConnectorError::ChallengeTimeout)
        ));
        let io = Answers(Err(InteractionError::Cancelled));
        let ctx = LoginContext::interactive(&io, CredentialSet::new());
        assert!(matches!(
            ctx.challenge(otp()).await,
            Err(ConnectorError::ChallengeCancelled)
        ));
    }

    #[tokio::test]
    async fn sca_requests_need_an_interactive_context() {
        let set = FixtureSet::from_static(&[
            (
                "1.json",
                r#"{"request":{"method":"POST","path":"/login"},"response":{"status":200}}"#,
            ),
            (
                "2.json",
                r#"{"request":{"method":"GET","path":"/accounts"},"response":{"status":200}}"#,
            ),
        ])
        .unwrap();
        let http = HttpClient::replay(set).unwrap();
        let login =
            || HttpRequest::post(Url::parse("https://b.invalid/login").unwrap()).triggers_sca();

        // Outside a context: refused, whatever the mode.
        assert!(matches!(
            http.send(login()).await,
            Err(ConnectorError::Broken { .. })
        ));
        // Unattended: refused before anything is sent.
        let ctx = LoginContext::unattended();
        assert!(matches!(
            ctx.send(&http, login()).await,
            Err(ConnectorError::ScaRequired)
        ));
        assert_eq!(ctx.refused_requests(), 1);
        assert_eq!(ctx.sca_requests_sent(), 0, "a refusal sends nothing");
        assert_eq!(http.request_count(), 0);
        // Interactive: sent, and counted.
        let io = Answers(Ok(()));
        let ctx = LoginContext::interactive(&io, CredentialSet::new());
        assert_eq!(ctx.send(&http, login()).await.unwrap().status(), 200);
        assert_eq!(ctx.sca_requests_sent(), 1);
        assert_eq!(http.request_count(), 1);
        // A plain request is not an OTP trigger: it is not counted as one.
        let plain = HttpRequest::get(Url::parse("https://b.invalid/accounts").unwrap());
        assert_eq!(ctx.send(&http, plain).await.unwrap().status(), 200);
        assert_eq!(ctx.sca_requests_sent(), 1);
        assert_eq!(http.request_count(), 2);
    }

    /// A ledger that records its markers, and can refuse to commit them.
    #[derive(Default)]
    struct Ledger {
        sent: AtomicUsize,
        accepted: AtomicUsize,
        refuse_sent: bool,
        refuse_accepted: bool,
    }

    #[async_trait]
    impl ReloginLedger for Ledger {
        async fn password_sent(&self) -> Result<(), ConnectorError> {
            if self.refuse_sent {
                return Err(ConnectorError::Network("marker not committed".to_owned()));
            }
            self.sent.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        async fn password_accepted(&self) -> Result<(), ConnectorError> {
            if self.refuse_accepted {
                return Err(ConnectorError::Network("marker not committed".to_owned()));
            }
            self.accepted.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    fn submits(count: usize) -> HttpClient {
        let fixtures: Vec<(&str, &str)> = [
            (
                "1.json",
                r#"{"request":{"method":"POST","path":"/login"},"response":{"status":200}}"#,
            ),
            (
                "2.json",
                r#"{"request":{"method":"POST","path":"/login"},"response":{"status":200}}"#,
            ),
        ]
        .into_iter()
        .take(count)
        .collect();
        HttpClient::replay(FixtureSet::from_static(&fixtures).unwrap()).unwrap()
    }

    /// The one marked request of a re-login (it carries no body here).
    fn marked_submit() -> HttpRequest {
        HttpRequest::post(Url::parse("https://b.invalid/login").unwrap()).triggers_sca()
    }

    fn relogin_creds() -> CredentialSet {
        CredentialSet::new()
            .with("username", "jane.doe")
            .with("password", "not-a-real-password")
    }

    #[tokio::test]
    async fn relogin_is_unattended_with_credentials() {
        let ledger = Ledger::default();
        let target = RedirectTarget::new(
            Url::parse("https://app.invalid/cb").unwrap(),
            SecretString::new("s"),
        );
        let ctx =
            LoginContext::unattended_relogin(relogin_creds(), &ledger).with_redirect_target(target);
        assert!(ctx.is_unattended());
        assert!(ctx.is_relogin());
        assert_eq!(
            ctx.credentials_required().unwrap().expose("password"),
            Some("not-a-real-password")
        );
        assert!(
            ctx.redirect_target().is_none(),
            "no redirect without the user"
        );
        assert!(matches!(
            ctx.challenge(otp()).await,
            Err(ConnectorError::ScaRequired)
        ));
        // A plain unattended context is not a re-login, whatever it is told.
        let plain = LoginContext::unattended();
        plain.record_password_only_step();
        assert!(!plain.is_relogin());
        let http = submits(1);
        assert!(matches!(
            plain.send(&http, marked_submit()).await,
            Err(ConnectorError::ScaRequired)
        ));
        assert_eq!(http.request_count(), 0);
    }

    #[tokio::test]
    async fn relogin_refuses_a_marked_request_before_the_announcement() {
        let ledger = Ledger::default();
        let ctx = LoginContext::unattended_relogin(relogin_creds(), &ledger);
        let http = submits(1);
        assert!(matches!(
            ctx.send(&http, marked_submit()).await,
            Err(ConnectorError::ScaRequired)
        ));
        assert_eq!(ctx.refused_requests(), 1);
        assert_eq!(ctx.sca_requests_sent(), 0);
        assert_eq!(ledger.sent.load(Ordering::SeqCst), 0, "no marker written");
        assert_eq!(http.request_count(), 0, "nothing sent");
        assert!(!ctx.relogin_password_sent());
    }

    #[tokio::test]
    async fn relogin_lets_one_password_submit_through() {
        let ledger = Ledger::default();
        let ctx = LoginContext::unattended_relogin(relogin_creds(), &ledger);
        let http = submits(2);
        // Accepting before anything was sent is a connector bug.
        assert!(ctx.record_password_accepted().await.is_err());
        ctx.record_password_only_step();
        assert_eq!(
            ctx.send(&http, marked_submit()).await.unwrap().status(),
            200
        );
        assert_eq!(ledger.sent.load(Ordering::SeqCst), 1);
        assert_eq!(ctx.sca_requests_sent(), 1);
        assert!(ctx.relogin_password_sent());
        // Any other marked request, after it, is refused.
        assert!(matches!(
            ctx.send(&http, marked_submit()).await,
            Err(ConnectorError::ScaRequired)
        ));
        assert_eq!(ctx.refused_requests(), 1);
        assert_eq!(ledger.sent.load(Ordering::SeqCst), 1);
        assert_eq!(http.request_count(), 1);
        // Unmarked requests are unaffected.
        assert!(!ctx.relogin_accepted());
        ctx.record_password_accepted().await.unwrap();
        assert!(ctx.relogin_accepted());
        assert_eq!(ledger.accepted.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn relogin_sends_nothing_when_the_marker_cannot_be_written() {
        let ledger = Ledger {
            refuse_sent: true,
            ..Ledger::default()
        };
        let ctx = LoginContext::unattended_relogin(relogin_creds(), &ledger);
        ctx.record_password_only_step();
        let http = submits(1);
        assert!(matches!(
            ctx.send(&http, marked_submit()).await,
            Err(ConnectorError::Network(_))
        ));
        assert_eq!(http.request_count(), 0, "the submit never left");
        assert_eq!(ctx.sca_requests_sent(), 0);
        assert!(!ctx.relogin_password_sent());
        // The budget is spent all the same: no second try in this run.
        assert!(matches!(
            ctx.send(&http, marked_submit()).await,
            Err(ConnectorError::ScaRequired)
        ));
        assert_eq!(http.request_count(), 0);
    }

    #[tokio::test]
    async fn relogin_acceptance_needs_its_marker() {
        let ledger = Ledger {
            refuse_accepted: true,
            ..Ledger::default()
        };
        let ctx = LoginContext::unattended_relogin(relogin_creds(), &ledger);
        ctx.record_password_only_step();
        let http = submits(1);
        ctx.send(&http, marked_submit()).await.unwrap();
        assert!(ctx.record_password_accepted().await.is_err());
        assert!(!ctx.relogin_accepted(), "not accepted without the marker");
    }

    /// The counter measures dispatches, not answered challenges or successful
    /// responses: a request handed to the client counts even when it fails,
    /// and an unreachable user does not add to it.
    #[tokio::test]
    async fn sca_count_is_a_dispatch_count() {
        // No fixture for the marked request: replay fails, but it was sent.
        let http = HttpClient::replay(FixtureSet::default()).unwrap();
        let io = Answers(Err(InteractionError::Cancelled));
        let ctx = LoginContext::interactive(&io, CredentialSet::new());
        let login =
            HttpRequest::post(Url::parse("https://b.invalid/login").unwrap()).triggers_sca();
        assert!(ctx.send(&http, login).await.is_err());
        assert_eq!(ctx.sca_requests_sent(), 1);
        assert_eq!(http.request_count(), 1);

        // The user does not answer: one send, one challenge, no more.
        assert!(matches!(
            ctx.challenge(otp()).await,
            Err(ConnectorError::ChallengeCancelled)
        ));
        assert_eq!(ctx.sca_requests_sent(), 1);
        assert_eq!(ctx.challenge_attempts(), 1);
    }
}
