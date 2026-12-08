// SPDX-License-Identifier: AGPL-3.0-or-later
//! The IAG login, over plain HTTP, the way the bank's login SPA drives it:
//!
//! ```text
//! xld-keys.json (public config)
//! as-ano token (client_credentials)
//!   -> rs-ano identificationRouting -> rs-ano idps/userCheck
//! IAG authorize/generate/{key}  (JWE request object, PKCE "pas")
//!   -> IAG /am/oauth2/authorize -> ... (explicit redirects)
//!   -> IAG /am/json/authenticate (ForgeRock tree: password, maybe Sécur'Pass)
//!   -> successUrl (form_post page: code, id_token)
//!   -> IAG /am/oauth2/access_token (IAG id_token)
//! as-ext /api/oauth/v2/authorize (id_token_hint, PKCE) -> code
//! as-ext /api/oauth/v2/token -> access token (no refresh token)
//! rs-ext PUT bapi/user/v1/user/lastConnect (X-Id-Terminal: termId)
//! ```
//!
//! Every request that can make the bank push a Sécur'Pass notification goes
//! through [`LoginContext::send`] marked [`HttpRequest::triggers_sca`]: an
//! unattended context would refuse it before anything is sent.

use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};
use solde_connector_sdk::http::{HttpRequest, Method, Url};
use solde_connector_sdk::{Challenge, LoginContext, SecretString};

use crate::client::{self, BpClient};
use crate::config::Config;
use crate::error::{Error, Result};
use crate::protocol::{self, Announced, BankConfig, Callbacks, Generated, Pkce, Step};
use crate::session;

/// `Accept-API-Version` of the ForgeRock authenticate endpoint.
const AUTHENTICATE_API: &str = "resource=2.1, protocol=1.0";
/// `Accept-API-Version` of the ForgeRock sessions endpoint. [live]
const SESSIONS_API: &str = "resource=4.0";

/// Which command drives the login.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Full login: a Sécur'Pass is accepted and waited for.
    Login,
    /// Password-only login on a trusted device: stops before the password if
    /// the server announces anything else, and never waits for a Sécur'Pass.
    Relogin,
    /// Reads what the first step announces, keeps the keypad hashes, and
    /// stops: no keypad position is asked and no password is ever sent.
    Precheck,
}

/// How an interactive login ended.
pub enum Outcome {
    LoggedIn(Tokens),
    /// `relogin` stopped on purpose; the strings say why.
    Stopped(Vec<String>),
    /// `precheck` read the first step and stopped, by design.
    Prechecked,
}

/// What a login run saw, for the journal (`src/journal.rs`): protocol codes
/// and image hashes only. Filled as the run goes, so a run that fails half
/// way still says how far it got. Never a password, a position or an
/// identifier.
#[derive(Default)]
pub struct LoginTrace {
    pub keypad: Option<KeypadReport>,
    /// `true` once the first step of the tree was read.
    pub first_step_read: bool,
    /// The factors the first step announced, before any password.
    pub before_password: Vec<String>,
    /// The SCA signals of that first step (empty: a password and nothing else).
    pub signals: Vec<String>,
    /// `true` once the password submit returned: the bank has the password.
    pub password_sent: bool,
    /// The factors of the step that followed the password, if one did.
    pub after_password: Vec<String>,
    /// The SCA signals of that step. A step with no `factors` (a bare
    /// confirmation, a polling wait, an unknown callback) still has some.
    pub after_signals: Vec<String>,
    /// `true` when the tree granted a session with no factor at all.
    pub no_factor: bool,
    /// `true` when a Sécur'Pass was validated during this run.
    pub securpass: bool,
}

impl LoginTrace {
    /// Records the callbacks step that followed the password.
    pub fn read_after_password(&mut self, after: &protocol::Announced) {
        self.after_password = after.factors.clone();
        self.after_signals = after.sca_signals();
    }
}

/// What the as-ext token answer says. The token stays in memory.
pub struct Tokens {
    pub access_token: SecretString,
    pub expires_in: Option<String>,
    pub refresh_token: bool,
    pub claims: Option<protocol::IdTokenClaims>,
}

/// What the keypad looked like, for the report (hashes only).
pub struct KeypadReport {
    pub hashes: Vec<String>,
}

pub async fn bank_config(client: &mut BpClient) -> Result<BankConfig> {
    let response = client
        .send(
            HttpRequest::get(client::url(protocol::CONFIG_URL)?)
                .header("cache-control", "no-store"),
        )
        .await?;
    let status = response.status();
    client.note(
        "GET icgauth se-connecter/assets/xld-keys.json",
        Some(status),
        "public configuration",
    );
    if !response.is_success() {
        return Err(Error::Protocol(format!(
            "the public configuration answered status {status}"
        )));
    }
    BankConfig::parse(response.text()?)
}

/// The anonymous token of the pre-login calls. [live] [bank-js]
async fn anonymous_token(client: &mut BpClient, bank: &BankConfig) -> Result<SecretString> {
    let request = HttpRequest::post(client::url(&bank.ano_token_url)?).form(&[
        ("grant_type", "client_credentials"),
        ("client_id", &bank.ano_client_id),
        ("scope", ""),
    ]);
    let response = client
        .send(request.header("accept", "application/json"))
        .await?;
    let status = response.status();
    let value: Value = response.json().unwrap_or(Value::Null);
    let token = value
        .get("access_token")
        .and_then(Value::as_str)
        .map(SecretString::new);
    client.note(
        "POST as-ano /api/oauth/v2/token (client_credentials)",
        Some(status),
        format!(
            "access token {}, expires_in {}",
            if token.is_some() { "present" } else { "absent" },
            value
                .get("expires_in")
                .map(ToString::to_string)
                .unwrap_or_else(|| "absent".to_owned())
        ),
    );
    token.ok_or_else(|| Error::Protocol(format!("no anonymous token (status {status})")))
}

fn anonymous_call(token: &SecretString, cdetab: &str, request: HttpRequest) -> HttpRequest {
    request
        .bearer(token.expose())
        .header("accept", "application/json")
        .header("x-cdetab", cdetab)
}

/// Identification routing and IdP check: who the identifier is, and whether
/// it logs in through IAG. Returns the identifier the IAG tree expects.
async fn identify(
    client: &mut BpClient,
    bank: &BankConfig,
    config: &Config,
    identifier: &str,
) -> Result<String> {
    let token = anonymous_token(client, bank).await?;
    let url = client::url(&format!(
        "{}/bapi/user/v1/users/identificationRouting",
        bank.ano_rs_url
    ))?;
    let request = anonymous_call(&token, &config.cdetab, HttpRequest::post(url)).json(
        &protocol::identification_routing_body(identifier, &config.cdetab),
    )?;
    let response = client.send(request).await?;
    let status = response.status();
    let routing = protocol::parse_routing(&response.json().unwrap_or(Value::Null));
    client.note(
        "POST rs-ano bapi/user/v1/users/identificationRouting",
        Some(status),
        format!(
            "userCode {}, bankId {}, {} subscribe type(s): {}",
            present(routing.user_code.is_some()),
            match &routing.bank_id {
                Some(bank_id) if *bank_id == config.cdetab => "matches BP_CDETAB",
                Some(_) => "DIFFERS from BP_CDETAB",
                None => "absent",
            },
            routing.subscribe_types.len(),
            routing
                .subscribe_types
                .iter()
                .map(|code| protocol::code_or_redacted(code))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    );
    if !response.is_success() {
        return Err(Error::Protocol(format!(
            "identification routing answered status {status}"
        )));
    }
    let user_code = routing.user_code.unwrap_or_else(|| identifier.to_owned());

    let subscribe_type = routing
        .subscribe_types
        .first()
        .cloned()
        .unwrap_or_else(|| "1".to_owned());
    let url = client::url(&format!(
        "{}/bapi/authenticationSetting/v1/idps/userCheck",
        bank.ano_rs_url
    ))?;
    let request = anonymous_call(&token, &config.cdetab, HttpRequest::post(url)).json(
        &protocol::user_check_body(&user_code, &config.cdetab, &subscribe_type),
    )?;
    let response = client.send(request).await?;
    let status = response.status();
    let idp = protocol::idp_type(&response.json().unwrap_or(Value::Null));
    client.note(
        "POST rs-ano bapi/authenticationSetting/v1/idps/userCheck",
        Some(status),
        format!(
            "idpType {}",
            idp.as_deref()
                .map(protocol::code_or_redacted)
                .unwrap_or_else(|| "absent".to_owned())
        ),
    );
    if let Some(idp) = idp
        && !idp.eq_ignore_ascii_case("IAG")
    {
        return Err(Error::Stopped(format!(
            "this identifier logs in through {}, not IAG: the probe only speaks IAG",
            protocol::code_or_redacted(&idp)
        )));
    }
    Ok(user_code)
}

/// One IAG transaction, opened and ready for its first authenticate call.
struct Transaction {
    generated: Generated,
    /// The "pas" PKCE pair, bound to the JWE through its challenge.
    pas: Pkce,
    authenticate_url: Url,
}

async fn open_transaction(
    client: &mut BpClient,
    bank: &BankConfig,
    config: &Config,
    typ_act: &str,
    login: &str,
) -> Result<Transaction> {
    let iag = bank.iag(&config.cdetab);
    let pas = Pkce::new()?;
    let session_id = protocol::random_token(24)?;
    let nonce = protocol::random_token(16)?;
    let state = protocol::random_token(16)?;
    let body = protocol::generate_body(&protocol::GenerateParams {
        typ_act,
        code_challenge: &pas.challenge,
        cdetab: &config.cdetab,
        session_id: &session_id,
        nonce: &nonce,
        state: &state,
        brand: &config.brand,
        login,
        service_type: &config.service_type,
    });
    let url = client::url(&format!(
        "{iag}/authorize/generate/{}",
        bank.jwe_factory_api_key
    ))?;
    let response = client
        .send(
            HttpRequest::post(url)
                .header("accept", "application/json")
                .json(&body)?,
        )
        .await?;
    let status = response.status();
    client.note(
        format!("POST IAG /authorize/generate/{{key}} (typ_act {typ_act})"),
        Some(status),
        "JWE request object",
    );
    if !response.is_success() {
        return Err(Error::Protocol(format!(
            "authorize/generate answered status {status}"
        )));
    }
    let generated = protocol::parse_generated(&response.json()?)?;

    let authorize = client::url(&generated.authorize)?;
    let landing = client
        .navigate(authorize, |next| {
            // The login SPA itself: nothing to learn from loading it.
            next.host_str()
                .is_some_and(|host| host.starts_with("www.icgauth."))
        })
        .await?;
    client.note(
        "GET IAG /am/oauth2/authorize (request=JWE)",
        Some(landing.response.status()),
        format!(
            "{} redirect(s), ended on {}{}, authorize URL length {}",
            landing.hops,
            client::shown(&landing.url),
            landing
                .stopped_at
                .as_ref()
                .map(|next| format!(" (next: {}, not loaded)", client::shown(next)))
                .unwrap_or_default(),
            generated.authorize.len()
        ),
    );

    let tree = if typ_act == "sso" { "sso" } else { "authent" };
    let authenticate_url = match &generated.authenticate_url {
        Some(url) => client::url(url)?,
        None => client::url(&format!(
            "{iag}/am/json/authenticate?authIndexType=service&authIndexValue={tree}"
        ))?,
    };
    Ok(Transaction {
        generated,
        pas,
        authenticate_url,
    })
}

fn authenticate_request(url: &Url, body: &Value) -> Result<HttpRequest> {
    Ok(HttpRequest::post(url.clone())
        .header("accept", "application/json")
        .header("accept-api-version", AUTHENTICATE_API)
        .header("x-requested-with", "XMLHttpRequest")
        .json(body)?)
}

/// Reads an authenticate answer: a step, or a refusal described without
/// quoting the body.
fn read_step(response: &solde_connector_sdk::http::HttpResponse) -> Result<Step> {
    let value: Value = response.json().unwrap_or(Value::Null);
    if !response.is_success() {
        let reason = value
            .get("reason")
            .and_then(Value::as_str)
            .map(protocol::code_or_redacted)
            .unwrap_or_else(|| "no reason".to_owned());
        return Err(Error::Protocol(format!(
            "authenticate answered status {} ({reason})",
            response.status()
        )));
    }
    protocol::parse_step(&value)
}

/// Full login, password-only login or precheck. See [`Mode`]. `trace`
/// receives what the run saw, even when it fails.
pub async fn interactive(
    client: &mut BpClient,
    config: &Config,
    identifier: &SecretString,
    context: &LoginContext<'_>,
    mode: Mode,
    trace: &mut LoginTrace,
) -> Result<Outcome> {
    let bank = bank_config(client).await?;
    let login = identify(client, &bank, config, identifier.expose()).await?;
    let transaction = open_transaction(client, &bank, config, "auth", &login).await?;

    // The first authenticate call starts the tree. With a tree that begins on
    // a Sécur'Pass it could already push a notification: marked SCA.
    let request = authenticate_request(&transaction.authenticate_url, &json!({}))?.triggers_sca();
    let response = client.send_in(context, request).await?;
    let status = response.status();
    let mut step = match read_step(&response)? {
        Step::Callbacks(callbacks) => callbacks,
        Step::Success { success_url } => {
            client.note(
                "POST IAG /am/json/authenticate (start)",
                Some(status),
                "session granted without any factor",
            );
            trace.first_step_read = true;
            trace.no_factor = true;
            if mode == Mode::Precheck {
                return Ok(Outcome::Prechecked);
            }
            let tokens = finish(client, &bank, config, &transaction, success_url).await?;
            return Ok(Outcome::LoggedIn(tokens));
        }
    };
    let announced = protocol::announced(&step);
    client.note(
        "POST IAG /am/json/authenticate (start)",
        Some(status),
        describe(&announced),
    );
    let signals = announced.sca_signals();
    trace.first_step_read = true;
    trace.before_password = announced.factors.clone();
    trace.signals = signals.clone();

    if !announced.keypad.is_empty() {
        trace.keypad = Some(save_keypad(&config.state_dir, &announced)?);
    }

    if mode == Mode::Precheck {
        client.note(
            "precheck stop",
            None,
            "the first step was read; no position asked, no password sent",
        );
        return Ok(Outcome::Prechecked);
    }

    if mode == Mode::Relogin && !signals.is_empty() {
        client.note(
            "relogin safety stop",
            None,
            format!("before the password: {}", signals.join("; ")),
        );
        return Ok(Outcome::Stopped(signals));
    }

    if announced.factors.first().map(String::as_str) == Some("PASSWORD") {
        let positions = ask_positions(&config.state_dir, &announced)?;
        let password = protocol::password_value(&announced.keypad, &positions)?;
        let body = protocol::password_answer(&step, &password)?;
        let request = authenticate_request(&transaction.authenticate_url, &body)?.triggers_sca();
        let response = client.send_in(context, request).await?;
        trace.password_sent = true;
        let status = response.status();
        match read_step(&response) {
            Ok(Step::Success { success_url }) => {
                client.note(
                    "POST IAG /am/json/authenticate (password)",
                    Some(status),
                    "session granted: no second factor asked",
                );
                let tokens = finish(client, &bank, config, &transaction, success_url).await?;
                return Ok(Outcome::LoggedIn(tokens));
            }
            Ok(Step::Callbacks(next)) => {
                let after = protocol::announced(&next);
                client.note(
                    "POST IAG /am/json/authenticate (password)",
                    Some(status),
                    format!("next step: {}", describe(&after)),
                );
                trace.read_after_password(&after);
                if after.factors.iter().any(|factor| factor == "PASSWORD") {
                    return Err(Error::Stopped(
                        "the password step came back (wrong positions?): stopped before the \
                         account locks"
                            .to_owned(),
                    ));
                }
                if mode == Mode::Relogin {
                    let mut reasons = vec![
                        "an SCA was asked AFTER the password, not announced before it".to_owned(),
                    ];
                    reasons.extend(after.sca_signals());
                    client.note("relogin safety stop", None, reasons.join("; "));
                    return Ok(Outcome::Stopped(reasons));
                }
                step = next;
            }
            Err(err) => {
                client.note(
                    "POST IAG /am/json/authenticate (password)",
                    Some(status),
                    "refused",
                );
                return Err(err);
            }
        }
    }

    // Only a full login gets here: a Sécur'Pass (or another factor) is asked.
    let announced = protocol::announced(&step);
    if announced.factors.first().map(String::as_str) != Some("SECURPASS") {
        return Err(Error::Stopped(format!(
            "the bank asks for {}: the probe only handles PASSWORD and SECURPASS",
            announced.factors.join(", ")
        )));
    }
    let success_url = securpass(client, context, &transaction, step, &announced).await?;
    trace.securpass = true;
    let tokens = finish(client, &bank, config, &transaction, success_url).await?;
    Ok(Outcome::LoggedIn(tokens))
}

/// The Sécur'Pass branch: the user validates in the app, the probe polls the
/// tree with the confirmation callback until it grants a session. [bank-js]
async fn securpass(
    client: &mut BpClient,
    context: &LoginContext<'_>,
    transaction: &Transaction,
    mut step: Callbacks,
    announced: &Announced,
) -> Result<Option<String>> {
    let (interval_ms, ttl_s) = announced.polling.unwrap_or((3000, 180));
    context
        .challenge(Challenge::AppValidation {
            label: "Validate the login in the Sécur'Pass app on your phone".to_owned(),
        })
        .await?;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(ttl_s.clamp(30, 600));
    let mut polls = 0;
    loop {
        polls += 1;
        let request =
            authenticate_request(&transaction.authenticate_url, &protocol::poll_answer(&step))?;
        let response = client.send(request).await?;
        let status = response.status();
        match read_step(&response)? {
            Step::Success { success_url } => {
                client.note(
                    "Sécur'Pass polling",
                    Some(status),
                    format!(
                        "validated after {polls} poll(s), every {interval_ms} ms (time to live {ttl_s} s)"
                    ),
                );
                return Ok(success_url);
            }
            Step::Callbacks(next) => {
                let now = protocol::announced(&next);
                if now.factors.first().map(String::as_str) != Some("SECURPASS") {
                    return Err(Error::Protocol(format!(
                        "the Sécur'Pass step turned into {}",
                        describe(&now)
                    )));
                }
                step = next;
            }
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(Error::Protocol(format!(
                "the Sécur'Pass was not validated within {ttl_s} s"
            )));
        }
        tokio::time::sleep(Duration::from_millis(interval_ms.clamp(1000, 10_000))).await;
    }
}

/// From the tree's `successUrl` to an as-ext access token.
async fn finish(
    client: &mut BpClient,
    bank: &BankConfig,
    config: &Config,
    transaction: &Transaction,
    success_url: Option<String>,
) -> Result<Tokens> {
    let iag = bank.iag(&config.cdetab);
    let success_url = success_url
        .ok_or_else(|| Error::Protocol("the session answer has no successUrl".to_owned()))?;
    let landing = client
        .navigate(client::url(&success_url)?, |next| {
            client::query_param(next, "code").is_some()
        })
        .await?;
    let form = if landing.stopped_at.is_none() {
        protocol::parse_form_post(landing.response.text().unwrap_or_default())
    } else {
        protocol::FormPost::default()
    };
    let (action, code, form_id_token) = match &landing.stopped_at {
        // A plain redirect instead of a form_post page.
        Some(next) => (
            Some(format!(
                "{}://{}{}",
                next.scheme(),
                next.host_str().unwrap_or_default(),
                next.path()
            )),
            client::query_param(next, "code"),
            client::query_param(next, "id_token"),
        ),
        None => (
            form.action.clone(),
            form.fields.get("code").cloned(),
            form.fields.get("id_token").cloned(),
        ),
    };
    client.note(
        "GET IAG successUrl",
        Some(landing.response.status()),
        format!(
            "{} redirect(s); action {}, code {}, id_token {}, state {}",
            landing.hops,
            present(action.is_some()),
            present(code.is_some()),
            present(form_id_token.is_some()),
            present(form.fields.contains_key("state")),
        ),
    );
    let code =
        code.ok_or_else(|| Error::Protocol("no authorization code after the tree".to_owned()))?;
    let action = action.unwrap_or_default();

    // The IAG id_token, as the SPA gets it (falls back to the form's).
    let request =
        HttpRequest::post(client::url(&format!("{iag}/am/oauth2/access_token"))?).form(&[
            ("client_id", &transaction.generated.client_id),
            ("code", &code),
            ("grant_type", "authorization_code"),
            ("redirect_uri", &action),
            ("code_verifier", &transaction.pas.verifier),
        ]);
    let response = client
        .send(request.header("accept", "application/json"))
        .await?;
    let status = response.status();
    let value: Value = response.json().unwrap_or(Value::Null);
    let iag_id_token = value
        .get("id_token")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or(form_id_token);
    client.note(
        "POST IAG /am/oauth2/access_token",
        Some(status),
        format!("IAG id_token {}", present(iag_id_token.is_some())),
    );
    let id_token = iag_id_token
        .ok_or_else(|| Error::Protocol("no IAG id_token to hand to as-ext".to_owned()))?;

    as_ext_token(client, bank, config, &id_token).await
}

/// as-ext authorize with the IAG `id_token_hint`, then the token. [live] [bank-js]
async fn as_ext_token(
    client: &mut BpClient,
    bank: &BankConfig,
    config: &Config,
    id_token: &str,
) -> Result<Tokens> {
    let pkce = Pkce::new()?;
    let state = protocol::random_token(16)?;
    let nonce = protocol::random_token(16)?;
    let query = [
        ("response_type", "code"),
        ("id_token_hint", id_token),
        ("code_challenge", &pkce.challenge),
        ("code_challenge_method", "S256"),
        ("client_id", &bank.ria_iag_client_id),
        ("redirect_uri", &config.continue_url),
        ("scope", ""),
        ("state", &state),
        ("nonce", &nonce),
        ("claims", &protocol::claims_parameter()),
    ]
    .iter()
    .map(|(key, value)| format!("{key}={}", protocol::encode(value)))
    .collect::<Vec<_>>()
    .join("&");
    let url = client::url(&format!(
        "{}{}?{query}",
        bank.auth_as_url, bank.authorize_as_path
    ))?;
    let request = HttpRequest::new(Method::Get, url).header("accept", "application/json");
    let response = client.send(request).await?;
    let status = response.status();
    let code = if (300..400).contains(&status) {
        response
            .header("location")
            .and_then(|location| Url::parse(location).ok())
            .and_then(|next| client::query_param(&next, "code"))
    } else {
        let value: Value = response.json().unwrap_or(Value::Null);
        value
            .pointer("/parameters/code")
            .or_else(|| value.get("code"))
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    client.note(
        "GET as-ext /api/oauth/v2/authorize (id_token_hint)",
        Some(status),
        format!("code {}", present(code.is_some())),
    );
    let code = code.ok_or_else(|| {
        Error::Protocol(format!("as-ext authorize gave no code (status {status})"))
    })?;

    let request = HttpRequest::post(client::url(&format!(
        "{}/api/oauth/v2/token",
        bank.auth_as_url
    ))?)
    .form(&[
        ("grant_type", "authorization_code"),
        ("client_id", &bank.ria_iag_client_id),
        ("code", &code),
        ("code_verifier", &pkce.verifier),
        ("redirect_uri", &config.continue_url),
    ]);
    let response = client
        .send(request.header("accept", "application/json"))
        .await?;
    let status = response.status();
    let value: Value = response.json().unwrap_or(Value::Null);
    let access_token = value.get("access_token").and_then(Value::as_str);
    let tokens = Tokens {
        access_token: SecretString::new(access_token.unwrap_or_default()),
        expires_in: value.get("expires_in").map(ToString::to_string),
        refresh_token: value.get("refresh_token").is_some(),
        claims: value
            .get("id_token")
            .and_then(Value::as_str)
            .and_then(protocol::id_token_claims),
    };
    client.note(
        "POST as-ext /api/oauth/v2/token",
        Some(status),
        format!(
            "access token {}, expires_in {}, refresh_token {}",
            present(access_token.is_some()),
            tokens.expires_in.as_deref().unwrap_or("absent"),
            present(tokens.refresh_token)
        ),
    );
    if access_token.is_none() {
        return Err(Error::Protocol(format!(
            "no access token (status {status})"
        )));
    }
    Ok(tokens)
}

/// `PUT bapi/user/v1/user/lastConnect` with the device id, as the SPA does
/// after each login. [live] [bank-js] [woob]
pub async fn last_connect(
    client: &mut BpClient,
    bank: &BankConfig,
    tokens: &Tokens,
    term_id: &str,
) -> Result<u16> {
    let url = client::url(&format!("{}/user/v1/user/lastConnect", bank.auth_rs_url))?;
    let request = HttpRequest::new(Method::Put, url)
        .bearer(tokens.access_token.expose())
        .header("accept", "application/json")
        .header("x-id-terminal", term_id)
        .json(&json!({}))?;
    let response = client.send(request).await?;
    let status = response.status();
    client.note(
        "PUT rs-ext bapi/user/v1/user/lastConnect",
        Some(status),
        "X-Id-Terminal: termId",
    );
    Ok(status)
}

/// What `getSessionInfo` says about the IAG session cookie. [live]
pub struct SessionInfo {
    pub status: u16,
    pub fields: Vec<(String, String)>,
}

pub async fn session_info(
    client: &mut BpClient,
    bank: &BankConfig,
    config: &Config,
) -> Result<SessionInfo> {
    let url = client::url(&format!(
        "{}/am/json/sessions?_action=getSessionInfo",
        bank.iag(&config.cdetab)
    ))?;
    let request = HttpRequest::post(url)
        .header("accept", "application/json")
        .header("accept-api-version", SESSIONS_API)
        .json(&json!({}))?;
    let response = client.send(request).await?;
    let status = response.status();
    let value: Value = response.json().unwrap_or(Value::Null);
    let fields = [
        "latestAccessTime",
        "maxIdleExpirationTime",
        "maxSessionExpirationTime",
    ]
    .iter()
    .filter_map(|key| {
        let text = value.get(*key)?.as_str()?;
        Some(((*key).to_owned(), relative(text)))
    })
    .collect();
    Ok(SessionInfo { status, fields })
}

/// `"in 7 min"` / `"12 min ago"` for an RFC 3339 time: the report needs the
/// distance, not the date.
fn relative(text: &str) -> String {
    let Ok(when) = chrono::DateTime::parse_from_rfc3339(text) else {
        return "(unreadable time)".to_owned();
    };
    let minutes = when
        .with_timezone(&chrono::Utc)
        .signed_duration_since(chrono::Utc::now())
        .num_minutes();
    if minutes >= 0 {
        format!("in {minutes} min")
    } else {
        format!("{} min ago", -minutes)
    }
}

/// How a silent token attempt ended.
pub enum Silent {
    Minted(Tokens),
    /// The session no longer opens a token: what the server asked instead.
    Refused(String),
}

/// Mints an access token from the IAG session cookie alone, through the `sso`
/// tree, in an **unattended** context: no credential, no interaction. A tree
/// that asks for a factor is reported, never answered. [live] [bank-js]
pub async fn silent_token(
    client: &mut BpClient,
    config: &Config,
    login_hint: &str,
) -> Result<(BankConfig, Silent)> {
    let bank = bank_config(client).await?;
    let context = LoginContext::unattended();
    let transaction = match open_transaction(client, &bank, config, "sso", login_hint).await {
        Ok(transaction) => transaction,
        Err(err) => return Ok((bank, Silent::Refused(format!("{err}")))),
    };
    let request = authenticate_request(&transaction.authenticate_url, &json!({}))?;
    let response = client.send_in(&context, request).await?;
    let status = response.status();
    let step = match read_step(&response) {
        Ok(step) => step,
        Err(err) => {
            client.note(
                "POST IAG /am/json/authenticate (sso)",
                Some(status),
                "refused",
            );
            return Ok((bank, Silent::Refused(format!("{err}"))));
        }
    };
    match step {
        Step::Success { success_url } => {
            client.note(
                "POST IAG /am/json/authenticate (sso)",
                Some(status),
                "session accepted, no factor",
            );
            let tokens = finish(client, &bank, config, &transaction, success_url).await?;
            Ok((bank, Silent::Minted(tokens)))
        }
        Step::Callbacks(callbacks) => {
            let announced = protocol::announced(&callbacks);
            let what = describe(&announced);
            client.note("POST IAG /am/json/authenticate (sso)", Some(status), &what);
            Ok((
                bank,
                Silent::Refused(format!(
                    "the sso tree asks for factors instead ({what}); unattended, nothing is answered"
                )),
            ))
        }
    }
}

/// A one-line, value-free description of a step.
pub fn describe(announced: &Announced) -> String {
    let mut parts = vec![format!(
        "callbacks [{}]",
        announced.callback_types.join(", ")
    )];
    parts.push(format!("factors [{}]", announced.factors.join(", ")));
    if let Some(state) = &announced.phase_state {
        parts.push(format!("phase.state {state}"));
    }
    if let Some(fallback) = &announced.fallback {
        parts.push(format!("fallback {fallback}"));
    }
    if let Some(retry) = &announced.retry_counter {
        parts.push(format!("retry_counter {retry}"));
    }
    if !announced.keypad.is_empty() {
        parts.push(format!(
            "keypad {} keys, size {}..{}",
            announced.keypad.len(),
            announced
                .min_size
                .map(|n| n.to_string())
                .unwrap_or_default(),
            announced
                .max_size
                .map(|n| n.to_string())
                .unwrap_or_default()
        ));
    }
    if let Some((interval, ttl)) = announced.polling {
        parts.push(format!("polling every {interval} ms, time to live {ttl} s"));
    }
    if !announced.options.is_empty() {
        parts.push(format!("options [{}]", announced.options.join(", ")));
    }
    if !announced.context_filled.is_empty() {
        parts.push(format!(
            "context filled [{}]",
            announced.context_filled.join(", ")
        ));
    }
    if !announced.context_empty.is_empty() {
        parts.push(format!(
            "context empty [{}]",
            announced.context_empty.join(", ")
        ));
    }
    parts.join("; ")
}

/// Writes the keypad images to `state/keypad/key-N.png` (owner-only) and
/// returns their hashes.
fn save_keypad(state_dir: &Path, announced: &Announced) -> Result<KeypadReport> {
    // The state dir first: creating `keypad` alone would leave a missing
    // state dir with the umask's default mode.
    session::create_private_dir(state_dir)?;
    let dir = state_dir.join("keypad");
    session::create_private_dir(&dir)?;
    let mut hashes = Vec::new();
    for (index, key) in announced.keypad.iter().enumerate() {
        session::write_private(&dir.join(format!("key-{}.png", index + 1)), &key.png)?;
        hashes.push(key.sha256());
    }
    Ok(KeypadReport { hashes })
}

/// Asks which keys the user would click, by position. The probe never learns
/// a digit: the images stay on disk for the user's eyes only.
fn ask_positions(state_dir: &Path, announced: &Announced) -> Result<Vec<usize>> {
    println!(
        "\nThe keypad images are in {}/key-1.png ... key-{}.png.",
        state_dir.join("keypad").display(),
        announced.keypad.len()
    );
    println!(
        "Open them, then type the POSITIONS (1 to {}) of your password's digits,",
        announced.keypad.len()
    );
    println!("in order, separated by spaces. Nothing is echoed, nothing is stored.");
    let text = rpassword::prompt_password("positions: ")?;
    let positions = protocol::parse_positions(&text)?;
    let min = announced.min_size.unwrap_or(1) as usize;
    let max = announced.max_size.unwrap_or(32) as usize;
    if positions.len() < min || positions.len() > max {
        return Err(Error::Usage(format!(
            "the password takes {min} to {max} keys, got {}",
            positions.len()
        )));
    }
    Ok(positions)
}

fn present(flag: bool) -> &'static str {
    if flag { "present" } else { "absent" }
}
