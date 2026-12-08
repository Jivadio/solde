// SPDX-License-Identifier: AGPL-3.0-or-later
//! The IAG login over plain HTTP, the way the bank's login web app drives it
//! (`docs/connectors/banque-populaire/protocol.md`):
//!
//! ```text
//! xld-keys.json (public configuration)
//! as-ano token (client_credentials)
//!   -> rs-ano identificationRouting -> rs-ano idps/userCheck (IAG only)
//! IAG authorize/generate/{key}   (JWE request object, PKCE)
//!   -> IAG /am/oauth2/authorize   (explicit redirects, allow-listed)
//!   -> IAG /am/json/authenticate  (ForgeRock tree: keypad password, maybe Sécur'Pass)
//!   -> successUrl                 (form_post page or redirect carrying a code)
//!   -> IAG /am/oauth2/access_token (IAG id_token)
//! as-ext authorize (id_token_hint, PKCE) -> code -> as-ext token (269 s, no refresh)
//! rs-ext PUT bapi/user/v1/user/lastConnect (X-Id-Terminal: termId)
//! ```
//!
//! The `sso` variant of the same transaction mints a new access token from
//! the session cookie alone: no credential, no interaction.
//!
//! OTP triggers: the first `authenticate` call of the `authent` tree and the
//! password submit can make the bank push a Sécur'Pass notification. Both are
//! marked [`HttpRequest::triggers_sca`] and go through [`LoginContext::send`].
//! The only exception is the first call of an unattended re-login, sent
//! unmarked once ADR-0005 § 5 condition 1 is proven (see
//! [`crate::RELOGIN_ACTIVATED`]).

use std::time::{Duration, Instant};

use serde_json::{Value, json};
use solde_connector_sdk::crypto::{self, Pkce};
use solde_connector_sdk::http::{HttpRequest, HttpResponse, Method, Url};
use solde_connector_sdk::{Challenge, ConnectorError, LoginContext, SecretString};

use crate::BanquePopulaire;
use crate::keypad::KeypadError;
use crate::protocol::{self, Act, Announced, BankConfig, Callbacks, Generated, Step};
use crate::session::{Jar, Token};

/// `Accept-API-Version` of the ForgeRock authenticate endpoint.
const AUTHENTICATE_API: &str = "resource=2.1, protocol=1.0";
/// Most hops one navigation may take.
const MAX_REDIRECTS: usize = 10;
/// Bounds on the Sécur'Pass polling the bank announces.
const POLL_MIN: Duration = Duration::from_secs(1);
const POLL_MAX: Duration = Duration::from_secs(10);
const POLL_TTL_MIN: u64 = 30;
const POLL_TTL_MAX: u64 = 600;
/// The Sécur'Pass polling when the bank does not announce it.
const POLL_DEFAULT: (u64, u64) = (3000, 180);

/// What a login is allowed to do.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// The owner is there: a Sécur'Pass is asked and waited for.
    Interactive,
    /// ADR-0005: password alone, read before it is sent; never a second factor.
    Relogin,
}

/// A login (or a silent token mint) in progress: the connector's HTTP client
/// and clock, plus the cookie jar it fills.
pub struct Flow<'a> {
    bank: &'a BanquePopulaire,
    pub jar: &'a mut Jar,
    region: &'a str,
}

/// Where an explicit navigation ended.
struct Landing {
    response: HttpResponse,
    /// Set when the caller's `stop` matched a redirect target: not loaded.
    stopped_at: Option<Url>,
}

/// One IAG transaction, opened and ready for its first authenticate call.
struct Transaction {
    generated: Generated,
    pkce: Pkce,
    authenticate_url: Url,
}

impl<'a> Flow<'a> {
    pub fn new(bank: &'a BanquePopulaire, jar: &'a mut Jar, region: &'a str) -> Self {
        Self { bank, jar, region }
    }

    fn now(&self) -> i64 {
        self.bank.clock.now().timestamp()
    }

    /// Adds the jar's cookies, after checking the host once more.
    fn prepare(&self, request: HttpRequest) -> Result<HttpRequest, ConnectorError> {
        if !protocol::host_allowed(request.url()) {
            return Err(ConnectorError::broken(
                "a request outside https://*.banquepopulaire.fr",
            ));
        }
        Ok(match self.jar.header(request.url(), self.now()) {
            Some(cookies) => request.header("cookie", &cookies),
            None => request,
        })
    }

    /// Sends a request that cannot make the bank send anything to the user.
    async fn send(&mut self, request: HttpRequest) -> Result<HttpResponse, ConnectorError> {
        let url = request.url().clone();
        let request = self.prepare(request)?;
        let response = self.bank.http.send(request).await?;
        let now = self.now();
        self.jar.absorb(&url, &response, now);
        Ok(response)
    }

    /// Sends a request through the login context, which refuses a marked
    /// request when nobody is there (or, in a re-login, any marked request
    /// but the one password submit).
    async fn send_in(
        &mut self,
        ctx: &LoginContext<'_>,
        request: HttpRequest,
    ) -> Result<HttpResponse, ConnectorError> {
        let url = request.url().clone();
        let request = self.prepare(request)?;
        let response = ctx.send(&self.bank.http, request).await?;
        let now = self.now();
        self.jar.absorb(&url, &response, now);
        Ok(response)
    }

    /// `GET url`, then follows `3xx` answers one by one while they stay on
    /// the allow-list. `stop` sees every redirect target first: when it says
    /// yes, the target is returned unloaded.
    async fn navigate(
        &mut self,
        url: Url,
        stop: impl Fn(&Url) -> bool,
    ) -> Result<Landing, ConnectorError> {
        let mut current = url;
        for _ in 0..=MAX_REDIRECTS {
            let response = self
                .send(
                    HttpRequest::get(current.clone())
                        .header("accept", "text/html,application/json"),
                )
                .await?;
            if !(300..400).contains(&response.status()) {
                return Ok(Landing {
                    response,
                    stopped_at: None,
                });
            }
            let location = response
                .header("location")
                .ok_or_else(|| ConnectorError::broken("a redirect without a Location"))?;
            let next = current
                .join(location)
                .map_err(|_| ConnectorError::broken("a redirect to an invalid URL"))?;
            if stop(&next) {
                return Ok(Landing {
                    response,
                    stopped_at: Some(next),
                });
            }
            if !protocol::host_allowed(&next) {
                return Err(ConnectorError::broken(
                    "a redirect left https://*.banquepopulaire.fr",
                ));
            }
            current = next;
        }
        Err(ConnectorError::broken("too many redirects"))
    }

    /// The public configuration of the login web app.
    pub async fn config(&mut self) -> Result<BankConfig, ConnectorError> {
        let url = protocol::bank_url(protocol::CONFIG_URL)?;
        let response = self
            .send(HttpRequest::get(url).header("accept", "application/json"))
            .await?;
        expect_success(&response, "public configuration")?;
        BankConfig::parse(&response.json()?)
    }

    /// The anonymous token of the pre-login calls.
    async fn anonymous_token(
        &mut self,
        config: &BankConfig,
    ) -> Result<SecretString, ConnectorError> {
        let request = HttpRequest::post(config.ano_token_url.clone())
            .form(&[
                ("grant_type", "client_credentials"),
                ("client_id", &config.ano_client_id),
                ("scope", ""),
            ])
            .header("accept", "application/json");
        let response = self.send(request).await?;
        expect_success(&response, "anonymous token")?;
        response
            .json::<Value>()?
            .get("access_token")
            .and_then(Value::as_str)
            .map(SecretString::new)
            .ok_or_else(|| ConnectorError::broken("anonymous token: no access token"))
    }

    /// Identification routing and IdP check. Returns the login the IAG tree
    /// expects; anything but an IAG identity provider stops here.
    async fn identify(
        &mut self,
        config: &BankConfig,
        identifier: &str,
    ) -> Result<String, ConnectorError> {
        let token = self.anonymous_token(config).await?;
        let anonymous = |request: HttpRequest| {
            request
                .bearer(token.expose())
                .header("accept", "application/json")
                .header("x-cdetab", self.region)
        };
        let url = protocol::bank_url(&format!(
            "{}/bapi/user/v1/users/identificationRouting",
            config.ano_rs_url
        ))?;
        let request = anonymous(HttpRequest::post(url)).json(
            &protocol::identification_routing_body(identifier, self.region),
        )?;
        let response = self.send(request).await?;
        match response.status() {
            s if (200..300).contains(&s) => {}
            // The bank does not know this identifier.
            400 | 404 => return Err(ConnectorError::AuthFailed),
            s => return Err(status_error("identification routing", s)),
        }
        let routing = protocol::parse_routing(&response.json()?);
        let user_code = routing.user_code.unwrap_or_else(|| identifier.to_owned());

        let url = protocol::bank_url(&format!(
            "{}/bapi/authenticationSetting/v1/idps/userCheck",
            config.ano_rs_url
        ))?;
        let subscribe_type = routing.subscribe_type.as_deref().unwrap_or("1");
        let request = anonymous(HttpRequest::post(url)).json(&protocol::user_check_body(
            &user_code,
            self.region,
            subscribe_type,
        ))?;
        let response = self.send(request).await?;
        expect_success(&response, "user check")?;
        match protocol::idp_type(&response.json()?) {
            Some(idp) if !idp.eq_ignore_ascii_case("IAG") => Err(ConnectorError::broken(format!(
                "this identifier logs in through {}, not IAG",
                protocol::code_or_redacted(&idp)
            ))),
            _ => Ok(user_code),
        }
    }

    /// Opens an IAG transaction, ready for its first authenticate call.
    async fn open_transaction(
        &mut self,
        config: &BankConfig,
        act: Act,
        login: &str,
    ) -> Result<Transaction, ConnectorError> {
        let iag = config.iag(self.region);
        let pkce = Pkce::new()?;
        let body = protocol::generate_body(act, &pkce.challenge, self.region, login)?;
        let url = protocol::bank_url(&format!(
            "{iag}/authorize/generate/{}",
            config.jwe_factory_api_key
        ))?;
        let response = self
            .send(
                HttpRequest::post(url)
                    .header("accept", "application/json")
                    .json(&body)?,
            )
            .await?;
        expect_success(&response, "authorize/generate")?;
        let generated = protocol::parse_generated(&response.json()?)?;

        // The authorize URL sets the transaction cookies; its last redirect
        // goes to the login web app, which has nothing to tell us.
        let landing = self
            .navigate(protocol::bank_url(&generated.authorize)?, |next| {
                next.host_str()
                    .is_some_and(|host| host.starts_with("www.icgauth."))
            })
            .await?;
        if landing.stopped_at.is_none() && !landing.response.is_success() {
            return Err(status_error("authorize", landing.response.status()));
        }
        let authenticate_url = match &generated.authenticate_url {
            Some(url) => protocol::bank_url(url)?,
            None => protocol::bank_url(&format!(
                "{iag}/am/json/authenticate?authIndexType=service&authIndexValue={}",
                act.tree()
            ))?,
        };
        Ok(Transaction {
            generated,
            pkce,
            authenticate_url,
        })
    }

    /// From the tree's `successUrl` to an authenticated access token.
    async fn finish(
        &mut self,
        config: &BankConfig,
        transaction: &Transaction,
        success_url: Option<String>,
    ) -> Result<Token, ConnectorError> {
        let success_url =
            success_url.ok_or_else(|| ConnectorError::broken("the session has no successUrl"))?;
        let landing = self
            .navigate(protocol::bank_url(&success_url)?, |next| {
                query_param(next, "code").is_some()
            })
            .await?;
        let (action, code, form_id_token) = match &landing.stopped_at {
            // A plain redirect instead of a form_post page.
            Some(next) => (
                Some(format!(
                    "{}://{}{}",
                    next.scheme(),
                    next.host_str().unwrap_or_default(),
                    next.path()
                )),
                query_param(next, "code"),
                query_param(next, "id_token"),
            ),
            None => {
                expect_success(&landing.response, "successUrl")?;
                let mut form = protocol::parse_form_post(landing.response.text()?);
                (
                    form.action.take(),
                    form.fields.remove("code"),
                    form.fields.remove("id_token"),
                )
            }
        };
        let code = SecretString::new(
            code.ok_or_else(|| ConnectorError::broken("no authorization code after the tree"))?,
        );
        let action = action.unwrap_or_default();

        let url = protocol::bank_url(&format!(
            "{}/am/oauth2/access_token",
            config.iag(self.region)
        ))?;
        let request = HttpRequest::post(url)
            .form(&[
                ("client_id", &transaction.generated.client_id),
                ("code", code.expose()),
                ("grant_type", "authorization_code"),
                ("redirect_uri", &action),
                ("code_verifier", transaction.pkce.verifier.expose()),
            ])
            .header("accept", "application/json");
        let response = self.send(request).await?;
        expect_success(&response, "IAG token")?;
        let id_token = response
            .json::<Value>()?
            .get("id_token")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or(form_id_token)
            .map(SecretString::new)
            .ok_or_else(|| ConnectorError::broken("IAG token: no id_token"))?;
        self.as_ext_token(config, &id_token).await
    }

    /// The authenticated authorization server: a code for the IAG
    /// `id_token`, then the access token (no refresh token is issued).
    async fn as_ext_token(
        &mut self,
        config: &BankConfig,
        id_token: &SecretString,
    ) -> Result<Token, ConnectorError> {
        let pkce = Pkce::new()?;
        let mut url = protocol::bank_url(&format!(
            "{}{}",
            config.auth_as_url, config.authorize_as_path
        ))?;
        url.query_pairs_mut()
            .append_pair("response_type", "code")
            .append_pair("id_token_hint", id_token.expose())
            .append_pair("code_challenge", &pkce.challenge)
            .append_pair("code_challenge_method", "S256")
            .append_pair("client_id", &config.ria_iag_client_id)
            .append_pair("redirect_uri", protocol::CONTINUE_URL)
            .append_pair("scope", "")
            .append_pair("state", &crypto::random_token(16)?)
            .append_pair("nonce", &crypto::random_token(16)?)
            .append_pair("claims", &protocol::claims_parameter());
        let response = self
            .send(HttpRequest::get(url).header("accept", "application/json"))
            .await?;
        let status = response.status();
        let code = if (300..400).contains(&status) {
            response
                .header("location")
                .and_then(|location| Url::parse(location).ok())
                .and_then(|next| query_param(&next, "code"))
        } else {
            expect_success(&response, "authorize")?;
            let value: Value = response.json()?;
            value
                .pointer("/parameters/code")
                .or_else(|| value.get("code"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        };
        let code = SecretString::new(
            code.ok_or_else(|| ConnectorError::broken("authorize: no authorization code"))?,
        );

        let url = protocol::bank_url(&format!("{}/api/oauth/v2/token", config.auth_as_url))?;
        let request = HttpRequest::post(url)
            .form(&[
                ("grant_type", "authorization_code"),
                ("client_id", &config.ria_iag_client_id),
                ("code", code.expose()),
                ("code_verifier", pkce.verifier.expose()),
                ("redirect_uri", protocol::CONTINUE_URL),
            ])
            .header("accept", "application/json");
        let response = self.send(request).await?;
        expect_success(&response, "token")?;
        let value: Value = response.json()?;
        let access = value
            .get("access_token")
            .and_then(Value::as_str)
            .filter(|token| !token.is_empty())
            .ok_or_else(|| ConnectorError::broken("token: no access token"))?;
        let expires_in = value.get("expires_in").and_then(|v| match v {
            Value::Number(n) => n.as_i64(),
            Value::String(s) => s.parse().ok(),
            _ => None,
        });
        Ok(Token::new(access.to_owned(), expires_in, self.now()))
    }

    /// `PUT lastConnect` with the device id, as the login web app does after
    /// each login: it is how the bank binds the trusted device to the login.
    async fn last_connect(
        &mut self,
        config: &BankConfig,
        token: &Token,
        term_id: &str,
    ) -> Result<(), ConnectorError> {
        let url = protocol::bank_url(&format!("{}/user/v1/user/lastConnect", config.auth_rs_url))?;
        let request = HttpRequest::new(Method::Put, url)
            .bearer(&token.value)
            .header("accept", "application/json")
            .header("x-id-terminal", term_id)
            .json(&json!({}))?;
        let response = self.send(request).await?;
        expect_success(&response, "lastConnect")
    }

    /// A new access token from the session cookie alone, through the `sso`
    /// tree: no credential, no interaction, nothing marked. `None` when the
    /// bank no longer accepts the session (it asks for factors, or refuses):
    /// nothing is answered then.
    pub async fn silent_token(
        &mut self,
        config: &BankConfig,
    ) -> Result<Option<Token>, ConnectorError> {
        // No login hint: the session must stay free of the identifier.
        let transaction = self.open_transaction(config, Act::Sso, "").await?;
        let request = authenticate_request(&transaction.authenticate_url, &json!({}))?;
        let response = self.send(request).await?;
        match response.status() {
            s if (200..300).contains(&s) => {}
            401 | 403 => return Ok(None),
            s => return Err(status_error("authenticate (sso)", s)),
        }
        match protocol::parse_step(&response.json()?)? {
            Step::Success { success_url } => {
                Ok(Some(self.finish(config, &transaction, success_url).await?))
            }
            Step::Callbacks(_) => Ok(None),
        }
    }

    /// A password login: the whole interactive flow, or the unattended
    /// re-login of ADR-0005 (`mode`). Returns the access token; the jar then
    /// holds the new IAG session.
    pub async fn password_login(
        &mut self,
        ctx: &LoginContext<'_>,
        config: &BankConfig,
        mode: Mode,
        term_id: &str,
    ) -> Result<Token, ConnectorError> {
        let creds = ctx.credentials_required()?;
        let identifier = creds.expose_required("identifier")?.trim();
        let password = creds.expose_required("password")?;
        let login = self.identify(config, identifier).await?;
        let transaction = self.open_transaction(config, Act::Auth, &login).await?;

        // The first authenticate call starts the tree and announces its
        // factors. On a device the bank does not trust, it might already push
        // a Sécur'Pass: marked, until ADR-0005 § 5 condition 1 proves it sends
        // nothing. A re-login reads it unmarked: it only runs once proven.
        let mut first = authenticate_request(&transaction.authenticate_url, &json!({}))?;
        if mode == Mode::Interactive {
            first = first.triggers_sca();
        }
        let response = self.send_in(ctx, first).await?;
        let step = match read_step(&response, "authenticate")? {
            Step::Success { success_url } => {
                // A session without any factor: nothing was typed.
                return self
                    .logged_in(config, &transaction, success_url, term_id)
                    .await;
            }
            Step::Callbacks(step) => step,
        };
        let announced = protocol::announced(&step);

        if mode == Mode::Relogin {
            return self
                .relogin_password(
                    ctx,
                    config,
                    &transaction,
                    &step,
                    &announced,
                    password,
                    term_id,
                )
                .await;
        }

        let mut step = step;
        let mut announced = announced;
        if announced.first_factor() == Some("PASSWORD") {
            let typed = self
                .type_password(&announced, password)
                .map_err(|e| match e {
                    KeypadError::Unrecognised => {
                        ConnectorError::broken("the keypad images are not recognised")
                    }
                    // The stored password cannot be right: never send it.
                    KeypadError::NotDigits | KeypadError::Length => ConnectorError::AuthFailed,
                })?;
            let answer = protocol::password_answer(&step, typed.expose())?;
            let submit =
                authenticate_request(&transaction.authenticate_url, &answer)?.triggers_sca();
            let response = self.send_in(ctx, submit).await?;
            match read_step(&response, "password")? {
                Step::Success { success_url } => {
                    return self
                        .logged_in(config, &transaction, success_url, term_id)
                        .await;
                }
                Step::Callbacks(next) => {
                    let after = protocol::announced(&next);
                    if after.factors.iter().any(|f| f == "PASSWORD") {
                        // The keypad came back: a wrong password. Stop before
                        // a second attempt (three lock online access).
                        return Err(ConnectorError::AuthFailed);
                    }
                    step = next;
                    announced = after;
                }
            }
        }

        if announced.first_factor() != Some("SECURPASS") {
            return Err(ConnectorError::broken(format!(
                "unsupported factor {}",
                announced.first_factor().unwrap_or("(none)")
            )));
        }
        let success_url = self.securpass(ctx, &transaction, step, &announced).await?;
        self.logged_in(config, &transaction, success_url, term_id)
            .await
    }

    /// ADR-0005: send the password only if the first step announced it
    /// alone, through the one marked request the re-login context lets
    /// through, and record a recognised success before anything else.
    #[allow(clippy::too_many_arguments)]
    async fn relogin_password(
        &mut self,
        ctx: &LoginContext<'_>,
        config: &BankConfig,
        transaction: &Transaction,
        step: &Callbacks,
        announced: &Announced,
        password: &str,
        term_id: &str,
    ) -> Result<Token, ConnectorError> {
        if !announced.sca_signals().is_empty() || announced.first_factor() != Some("PASSWORD") {
            // A second factor is announced: stop before the password.
            return Err(ConnectorError::ScaRequired);
        }
        // A keypad it cannot read, or a stored password it could not type,
        // stops here too: never spend an attempt on a guess.
        let typed = self
            .type_password(announced, password)
            .map_err(|_| ConnectorError::ScaRequired)?;
        ctx.record_password_only_step();
        let answer = protocol::password_answer(step, typed.expose())?;
        let submit = authenticate_request(&transaction.authenticate_url, &answer)?.triggers_sca();
        let response = self.send_in(ctx, submit).await?;
        match response.status() {
            s if (200..300).contains(&s) => {}
            401 => return Err(ConnectorError::AuthFailed),
            _ => return Err(ConnectorError::broken("password: unrecognised answer")),
        }
        let value: Value = response
            .json()
            .map_err(|_| ConnectorError::broken("password: unrecognised answer"))?;
        match protocol::parse_step(&value) {
            Ok(Step::Success { success_url }) => {
                // Recognised: commit it before using the session.
                ctx.record_password_accepted().await?;
                self.logged_in(config, transaction, success_url, term_id)
                    .await
            }
            Ok(Step::Callbacks(next)) => {
                if protocol::announced(&next)
                    .factors
                    .iter()
                    .any(|f| f == "PASSWORD")
                {
                    Err(ConnectorError::AuthFailed)
                } else {
                    // A second factor after the password: answer nothing.
                    Err(ConnectorError::ScaRequired)
                }
            }
            Err(_) => Err(ConnectorError::broken("password: unrecognised answer")),
        }
    }

    fn type_password(
        &self,
        announced: &Announced,
        password: &str,
    ) -> Result<SecretString, KeypadError> {
        self.bank.keypad.type_password(
            &announced.keypad,
            password,
            (announced.min_size, announced.max_size),
        )
    }

    /// The Sécur'Pass: the owner approves in the bank's app, and the
    /// connector polls the tree with the confirmation callback, at the
    /// interval the bank announced, until it grants a session.
    async fn securpass(
        &mut self,
        ctx: &LoginContext<'_>,
        transaction: &Transaction,
        mut step: Callbacks,
        announced: &Announced,
    ) -> Result<Option<String>, ConnectorError> {
        let (interval_ms, ttl_s) = announced.polling.unwrap_or(POLL_DEFAULT);
        let interval = Duration::from_millis(interval_ms).clamp(POLL_MIN, POLL_MAX);
        let deadline =
            Instant::now() + Duration::from_secs(ttl_s.clamp(POLL_TTL_MIN, POLL_TTL_MAX));
        // Unattended: ScaRequired, before any poll.
        ctx.challenge(Challenge::AppValidation {
            label: "Approve the sign-in in the Banque Populaire app (Sécur'Pass)".to_owned(),
        })
        .await?;
        loop {
            let request =
                authenticate_request(&transaction.authenticate_url, &protocol::poll_answer(&step))?;
            let response = self.send(request).await?;
            match response.status() {
                s if (200..300).contains(&s) => {}
                // The tree ended without a session: refused in the app.
                401 => return Err(ConnectorError::ChallengeCancelled),
                s => return Err(status_error("Sécur'Pass", s)),
            }
            match protocol::parse_step(&response.json()?)? {
                Step::Success { success_url } => return Ok(success_url),
                Step::Callbacks(next) => {
                    if protocol::announced(&next).first_factor() != Some("SECURPASS") {
                        return Err(ConnectorError::broken(
                            "the Sécur'Pass step turned into another one",
                        ));
                    }
                    step = next;
                }
            }
            if Instant::now() + interval >= deadline {
                return Err(ConnectorError::ChallengeTimeout);
            }
            solde_connector_sdk::sleep(interval).await;
        }
    }

    /// The tree granted a session: tokens, then `lastConnect` with the device.
    async fn logged_in(
        &mut self,
        config: &BankConfig,
        transaction: &Transaction,
        success_url: Option<String>,
        term_id: &str,
    ) -> Result<Token, ConnectorError> {
        let token = self.finish(config, transaction, success_url).await?;
        // Best-effort: the session is open whatever this answers, and losing
        // it here would cost a new login (after a re-login, one the engine
        // will not attempt again). A device the bank stops trusting shows up
        // as a Sécur'Pass at the next interactive login.
        let _ = self.last_connect(config, &token, term_id).await;
        Ok(token)
    }
}

fn authenticate_request(url: &Url, body: &Value) -> Result<HttpRequest, ConnectorError> {
    HttpRequest::post(url.clone())
        .header("accept", "application/json")
        .header("accept-api-version", AUTHENTICATE_API)
        .header("x-requested-with", "XMLHttpRequest")
        .json(body)
}

/// An authenticate answer: a step, `AuthFailed` for a refusal (ForgeRock
/// answers `401` when the tree ends without a session).
fn read_step(response: &HttpResponse, what: &str) -> Result<Step, ConnectorError> {
    match response.status() {
        s if (200..300).contains(&s) => protocol::parse_step(&response.json()?),
        401 => Err(ConnectorError::AuthFailed),
        s => Err(status_error(what, s)),
    }
}

fn expect_success(response: &HttpResponse, what: &str) -> Result<(), ConnectorError> {
    if response.is_success() {
        Ok(())
    } else {
        Err(status_error(what, response.status()))
    }
}

/// A server error may pass (retried by the engine); anything else is a
/// protocol change.
pub fn status_error(what: &str, status: u16) -> ConnectorError {
    if status >= 500 {
        ConnectorError::Network(format!("{what}: status {status}"))
    } else {
        ConnectorError::broken(format!("{what}: unexpected status {status}"))
    }
}

/// The value of one query parameter. Never log it.
fn query_param(url: &Url, name: &str) -> Option<String> {
    url.query_pairs()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.into_owned())
}
