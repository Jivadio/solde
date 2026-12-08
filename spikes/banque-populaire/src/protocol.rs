// SPDX-License-Identifier: AGPL-3.0-or-later
//! What the probe knows about the bank's protocol, as pure functions with
//! unit tests: the public configuration file, the ForgeRock callbacks, the
//! virtual keypad, PKCE, the `form_post` page and the `id_token` claims.
//!
//! Provenance of each fact is in `README.md` ([live], [bank-js], [woob],
//! [picsou]). Nothing here is copied from Woob or picsou: their code was read
//! for the protocol only.

use std::collections::BTreeMap;

use base64::Engine as _;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::error::{Error, Result};

/// The login SPA's public configuration: client ids and host names. [bank-js]
pub const CONFIG_URL: &str =
    "https://www.icgauth.banquepopulaire.fr/se-connecter/assets/xld-keys.json";

/// The only hosts the probe talks to.
pub const ALLOWED_DOMAIN: &str = "banquepopulaire.fr";

/// `true` for `https://banquepopulaire.fr` and any `https://*.banquepopulaire.fr`.
pub fn host_allowed(url: &solde_connector_sdk::http::Url) -> bool {
    if url.scheme() != "https" {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host.to_ascii_lowercase();
    host == ALLOWED_DOMAIN || host.ends_with(&format!(".{ALLOWED_DOMAIN}"))
}

/// The entries of `xld-keys.json` the probe needs. They are read at run time
/// rather than written here, so the repository holds no bank API key and the
/// probe follows the bank when it rotates them. [bank-js]
#[derive(Clone)]
pub struct BankConfig {
    pub ano_token_url: String,
    pub ano_client_id: String,
    pub ano_rs_url: String,
    pub auth_as_url: String,
    pub authorize_as_path: String,
    /// Includes the `/bapi` prefix.
    pub auth_rs_url: String,
    /// `https://{0}-auth-iag.banquepopulaire.fr`: `{0}` is the `cdetab`.
    pub iag_base_url: String,
    pub jwe_factory_api_key: String,
    /// The as-ext client the customer area uses with an IAG `id_token_hint`.
    pub ria_iag_client_id: String,
}

impl BankConfig {
    pub fn parse(text: &str) -> Result<Self> {
        let value: Value = serde_json::from_str(text)?;
        let get = |key: &str| -> Result<String> {
            value
                .get(format!("#{key}#"))
                .and_then(Value::as_str)
                .filter(|entry| !entry.is_empty())
                .map(str::to_owned)
                .ok_or_else(|| {
                    Error::Protocol(format!("the public configuration has no {key} entry"))
                })
        };
        Ok(Self {
            ano_token_url: get("ANO_TOKEN_URL")?,
            ano_client_id: get("ANO_CLIENT_ID")?,
            ano_rs_url: get("ANO_RS_URL")?,
            auth_as_url: get("AUTH_AS_URL")?,
            authorize_as_path: get("AUTHORIZE_AS_PATH")?,
            auth_rs_url: get("AUTH_RS_URL")?,
            iag_base_url: get("IAG_BASE_URL")?,
            jwe_factory_api_key: get("JWE_FACTORY_API_KEY")?,
            ria_iag_client_id: get("RIA_IAG_CLIENT_ID")?,
        })
    }

    /// The IAG host of one regional bank.
    pub fn iag(&self, cdetab: &str) -> String {
        self.iag_base_url.replace("{0}", cdetab)
    }

    /// The data host, without the `/bapi` prefix.
    pub fn rs_ext_origin(&self) -> String {
        self.auth_rs_url
            .trim_end_matches('/')
            .trim_end_matches("/bapi")
            .to_owned()
    }
}

/// `POST bapi/user/v1/users/identificationRouting` body. [bank-js]
pub fn identification_routing_body(identifier: &str, cdetab: &str) -> Value {
    json!({
        "characteristics": {
            "bankId": cdetab,
            "iTEntityType": { "code": "03", "label": "BP" },
            "numberCode": "",
            "subscribeTypeItems": [],
            "userCode": identifier,
        }
    })
}

/// What the routing answer tells the probe. Values stay in memory; the report
/// only says whether they were present.
pub struct Routing {
    pub user_code: Option<String>,
    pub bank_id: Option<String>,
    pub subscribe_types: Vec<String>,
}

pub fn parse_routing(value: &Value) -> Routing {
    let characteristics = value.get("characteristics").unwrap_or(&Value::Null);
    let text = |key: &str| {
        characteristics
            .get(key)
            .and_then(Value::as_str)
            .filter(|entry| !entry.is_empty())
            .map(str::to_owned)
    };
    Routing {
        user_code: text("userCode"),
        bank_id: text("bankId"),
        subscribe_types: characteristics
            .get("subscribeTypeItems")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.get("code").and_then(Value::as_str))
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default(),
    }
}

/// `POST bapi/authenticationSetting/v1/idps/userCheck` body. [bank-js]
pub fn user_check_body(user_code: &str, cdetab: &str, subscribe_type: &str) -> Value {
    json!({
        "characteristics": {
            "subscribeType": { "code": subscribe_type },
            "userId": { "entityCode": cdetab, "id": user_code },
        }
    })
}

/// `userCheck.characteristics.idpType` (`IAG` for the new stack). [bank-js]
pub fn idp_type(value: &Value) -> Option<String> {
    value
        .pointer("/userCheck/characteristics/idpType")
        .and_then(|idp| match idp {
            Value::String(text) => Some(text.clone()),
            Value::Object(map) => map.get("code").and_then(Value::as_str).map(str::to_owned),
            _ => None,
        })
}

/// The parameters of one IAG transaction.
pub struct GenerateParams<'a> {
    /// `auth` (interactive tree) or `sso` (silent, session cookie).
    pub typ_act: &'a str,
    pub code_challenge: &'a str,
    pub cdetab: &'a str,
    pub session_id: &'a str,
    pub nonce: &'a str,
    pub state: &'a str,
    pub brand: &'a str,
    pub login: &'a str,
    pub service_type: &'a str,
}

/// `POST {iag}/authorize/generate/{apiKey}` body: the bank encrypts it into
/// the JWE `request` object of the authorize URL. [bank-js]
pub fn generate_body(params: &GenerateParams<'_>) -> Value {
    json!({
        "code_challenge": params.code_challenge,
        "context_metadata": {
            "bpce_bank_id": params.cdetab,
            "bpce_media": "web",
            "bpce_request_metadata": { "desc_key": { "typ_tech": "out-band" } },
            "bpce_session_id": params.session_id,
            "nonce": params.nonce,
            "state": params.state,
        },
        "enseigne": params.brand,
        "login": params.login,
        "response_mode": "form_post",
        "typ_act": params.typ_act,
        "typ_srv": params.service_type,
    })
}

/// The generate answer: where to go next. [bank-js]
pub struct Generated {
    pub client_id: String,
    pub authorize: String,
    pub authenticate_url: Option<String>,
}

pub fn parse_generated(value: &Value) -> Result<Generated> {
    let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_owned);
    Ok(Generated {
        client_id: text("client_id")
            .ok_or_else(|| Error::Protocol("the generate answer has no client_id".to_owned()))?,
        authorize: text("authorize").ok_or_else(|| {
            Error::Protocol("the generate answer has no authorize URL".to_owned())
        })?,
        authenticate_url: text("authenticate_url"),
    })
}

/// One ForgeRock step: either callbacks to answer, or a session.
pub enum Step {
    Callbacks(Callbacks),
    Success { success_url: Option<String> },
}

/// A ForgeRock callbacks answer, kept as JSON so it can be sent back as is.
pub struct Callbacks {
    pub auth_id: String,
    pub callbacks: Vec<Value>,
}

pub fn parse_step(value: &Value) -> Result<Step> {
    if value.get("tokenId").is_some() || value.get("successUrl").is_some() {
        return Ok(Step::Success {
            success_url: value
                .get("successUrl")
                .and_then(Value::as_str)
                .map(str::to_owned),
        });
    }
    let auth_id = value
        .get("authId")
        .and_then(Value::as_str)
        .ok_or_else(|| Error::Protocol("the step has neither tokenId nor authId".to_owned()))?;
    let callbacks = value
        .get("callbacks")
        .and_then(Value::as_array)
        .cloned()
        .ok_or_else(|| Error::Protocol("the step has an authId but no callbacks".to_owned()))?;
    Ok(Step::Callbacks(Callbacks {
        auth_id: auth_id.to_owned(),
        callbacks,
    }))
}

/// A key of the virtual keypad: an opaque id and a base64 PNG.
pub struct Key {
    pub id: String,
    pub png: Vec<u8>,
}

impl Key {
    pub fn sha256(&self) -> String {
        hex(&Sha256::digest(&self.png))
    }
}

/// What a step announces, read from its `MetadataCallback`. No value that
/// could identify the user is kept: device names, dates and texts only count
/// as "present".
#[derive(Default)]
pub struct Announced {
    pub callback_types: Vec<String>,
    /// `factors[].type`, upper-cased (`PASSWORD`, `SECURPASS`, `SMS`...).
    pub factors: Vec<String>,
    pub phase_state: Option<String>,
    pub fallback: Option<String>,
    pub retry_counter: Option<String>,
    pub min_size: Option<u64>,
    pub max_size: Option<u64>,
    pub keypad: Vec<Key>,
    /// `true` when a SecurPass factor carries a polling interval (ms) and a
    /// time to live (s).
    pub polling: Option<(u64, u64)>,
    /// Names of `context` / `context.desc_key` entries that hold a non-empty
    /// value (the values are never kept).
    pub context_filled: Vec<String>,
    /// Names of `context` entries that hold an empty value.
    pub context_empty: Vec<String>,
    /// `ConfirmationCallback` options (labels such as `submit`, `cancel`).
    pub options: Vec<String>,
}

/// Factor types the probe accepts before sending a password.
const PASSWORD_ONLY: &[&str] = &["PASSWORD"];

/// Words that mean a second factor or a notification is involved.
const SCA_HINTS: &[&str] = &[
    "SECURPASS",
    "SMS",
    "OTP",
    "CAP",
    "CLOUDCARD",
    "CERTIFICATE",
    "EMV",
    "NOTIF",
    "PUSH",
    "STEPUP",
];

impl Announced {
    /// Reasons not to send a password unattended, empty when the step
    /// announces a password and nothing else.
    pub fn sca_signals(&self) -> Vec<String> {
        let mut signals = Vec::new();
        if self.factors.is_empty() {
            signals.push("no factor announced".to_owned());
        }
        for factor in &self.factors {
            if !PASSWORD_ONLY.contains(&factor.as_str()) {
                signals.push(format!("factor {factor}"));
            }
        }
        if self.factors.len() > 1 {
            signals.push(format!("{} factors announced", self.factors.len()));
        }
        if let Some(state) = &self.phase_state {
            let upper = state.to_ascii_uppercase();
            if SCA_HINTS.iter().any(|hint| upper.contains(hint)) || upper.contains("ENROL") {
                signals.push(format!("phase.state {state}"));
            }
        }
        if self.polling.is_some() {
            signals.push("an asynchronous validation (polling) is announced".to_owned());
        }
        for name in &self.context_filled {
            let upper = name.to_ascii_uppercase();
            if upper.contains("SMS") || upper.contains("NOTIF") {
                signals.push(format!("context.{name} is filled"));
            }
        }
        for kind in &self.callback_types {
            if !matches!(
                kind.as_str(),
                "PasswordCallback" | "ConfirmationCallback" | "MetadataCallback"
            ) {
                signals.push(format!("callback {kind}"));
            }
        }
        signals
    }
}

/// Reads what a callbacks step announces.
pub fn announced(step: &Callbacks) -> Announced {
    let mut out = Announced::default();
    for callback in &step.callbacks {
        let kind = callback
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        out.callback_types.push(kind.to_owned());
        if kind == "ConfirmationCallback" {
            out.options = output(callback, "options")
                .and_then(Value::as_array)
                .map(|options| {
                    options
                        .iter()
                        .filter_map(Value::as_str)
                        .map(code_or_redacted)
                        .collect()
                })
                .unwrap_or_default();
        }
        if kind != "MetadataCallback" {
            continue;
        }
        let Some(data) = callback
            .pointer("/output/0/value")
            .map(|value| value.get("data").unwrap_or(value))
        else {
            continue;
        };
        out.phase_state = data
            .pointer("/phase/state")
            .and_then(Value::as_str)
            .map(code_or_redacted);
        out.fallback = data.pointer("/phase/fallback").map(short_scalar);
        out.retry_counter = data.pointer("/phase/retry_counter").map(short_scalar);
        for factor in data
            .get("factors")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let kind = factor
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_ascii_uppercase();
            out.factors.push(code_or_redacted(&kind));
            out.min_size = out.min_size.or(number(factor, "min_size"));
            out.max_size = out.max_size.or(number(factor, "max_size"));
            if let (Some(interval), Some(ttl)) = (
                number(factor, "asynchronousWaitingTime"),
                number(factor, "requestTimeToLive"),
            ) {
                out.polling = Some((interval, ttl));
            }
            if out.keypad.is_empty() {
                out.keypad = keypad(factor);
            }
        }
        if let Some(context) = data.get("context").and_then(Value::as_object) {
            classify(context, "", &mut out);
        }
    }
    out
}

fn classify(map: &serde_json::Map<String, Value>, prefix: &str, out: &mut Announced) {
    for (name, value) in map {
        let path = format!("{prefix}{name}");
        match value {
            Value::Object(inner) => classify(inner, &format!("{path}."), out),
            Value::Null => out.context_empty.push(path),
            Value::String(text) if text.is_empty() => out.context_empty.push(path),
            Value::Array(items) if items.is_empty() => out.context_empty.push(path),
            _ => out.context_filled.push(path),
        }
    }
}

fn output<'a>(callback: &'a Value, name: &str) -> Option<&'a Value> {
    callback
        .get("output")
        .and_then(Value::as_array)?
        .iter()
        .find(|entry| entry.get("name").and_then(Value::as_str) == Some(name))
        .and_then(|entry| entry.get("value"))
}

fn number(value: &Value, key: &str) -> Option<u64> {
    match value.get(key)? {
        Value::Number(number) => number.to_string().parse().ok(),
        Value::String(text) => text.parse().ok(),
        _ => None,
    }
}

/// Booleans and small numbers as text; anything else is withheld.
fn short_scalar(value: &Value) -> String {
    match value {
        Value::Bool(flag) => flag.to_string(),
        Value::Number(number) if number.to_string().len() <= 4 => number.to_string(),
        Value::Null => "null".to_owned(),
        Value::String(text) => code_or_redacted(text),
        _ => "(withheld)".to_owned(),
    }
}

/// Keeps a value only when it looks like a protocol code (`PASSWORD`,
/// `AUTHENTICATION`, `submit`), never free text.
pub fn code_or_redacted(text: &str) -> String {
    let code_like = !text.is_empty()
        && text.len() <= 40
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b':');
    if code_like {
        text.to_owned()
    } else {
        "(withheld)".to_owned()
    }
}

fn keypad(factor: &Value) -> Vec<Key> {
    factor
        .get("keyboard")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|key| {
            let id = key.get("id").and_then(Value::as_str)?;
            let image = key.get("image").and_then(Value::as_str)?;
            let image = image.rsplit_once(',').map_or(image, |(_, data)| data);
            let png = base64::engine::general_purpose::STANDARD
                .decode(image.trim())
                .ok()?;
            Some(Key {
                id: id.to_owned(),
                png,
            })
        })
        .collect()
}

/// `IDToken1`: the ids of the keys clicked, in order, joined by one space
/// (the SPA's keypad component does `keys.join(" ")`). [bank-js]
///
/// `positions` are 1-based indexes into the keypad as the bank sent it.
pub fn password_value(keypad: &[Key], positions: &[usize]) -> Result<String> {
    let mut ids = Vec::with_capacity(positions.len());
    for position in positions {
        let key = position
            .checked_sub(1)
            .and_then(|index| keypad.get(index))
            .ok_or_else(|| {
                Error::Usage(format!(
                    "position {position} is not on the keypad (1 to {})",
                    keypad.len()
                ))
            })?;
        ids.push(key.id.as_str());
    }
    Ok(ids.join(" "))
}

/// Parses `"3 7 1 0 ..."`-style positions (spaces or commas). `10` is the
/// tenth key.
pub fn parse_positions(text: &str) -> Result<Vec<usize>> {
    text.split(|c: char| c.is_whitespace() || c == ',')
        .filter(|part| !part.is_empty())
        .map(|part| {
            part.parse::<usize>()
                .map_err(|_| Error::Usage("positions are numbers from 1 to 10".to_owned()))
        })
        .collect()
}

/// The answer to send back: the callbacks as received, with the password
/// callback filled in. The `ConfirmationCallback` keeps the default the
/// server put in it (the SPA only changes it to cancel, fall back or ask for
/// audio). [bank-js]
pub fn password_answer(step: &Callbacks, password: &str) -> Result<Value> {
    let mut found = false;
    let mut callbacks = Vec::new();
    for callback in &step.callbacks {
        match callback.get("type").and_then(Value::as_str) {
            Some("PasswordCallback") => {
                let mut filled = callback.clone();
                let input = filled.pointer_mut("/input/0/value").ok_or_else(|| {
                    Error::Protocol("the PasswordCallback has no input".to_owned())
                })?;
                *input = Value::String(password.to_owned());
                callbacks.push(filled);
                found = true;
            }
            Some("ConfirmationCallback") => callbacks.push(callback.clone()),
            _ => {}
        }
    }
    if !found {
        return Err(Error::Protocol(
            "the step has no PasswordCallback".to_owned(),
        ));
    }
    Ok(json!({ "authId": step.auth_id, "callbacks": callbacks }))
}

/// The polling answer of an asynchronous factor: the confirmation callback
/// alone, as received. [bank-js]
pub fn poll_answer(step: &Callbacks) -> Value {
    let callbacks: Vec<Value> = step
        .callbacks
        .iter()
        .filter(|callback| {
            callback.get("type").and_then(Value::as_str) == Some("ConfirmationCallback")
        })
        .cloned()
        .collect();
    json!({ "authId": step.auth_id, "callbacks": callbacks })
}

/// The `form_post` page IAG answers at the end of a tree: the probe reads the
/// form's action and its `code`, `id_token` and `state` inputs. [bank-js]
#[derive(Default)]
pub struct FormPost {
    pub action: Option<String>,
    pub fields: BTreeMap<String, String>,
}

pub fn parse_form_post(html: &str) -> FormPost {
    let mut form = FormPost {
        action: attribute(html, "action").map(|action| unescape(&action)),
        fields: BTreeMap::new(),
    };
    let mut rest = html;
    while let Some(start) = rest.find("<input") {
        let tail = &rest[start..];
        let end = tail.find('>').unwrap_or(tail.len());
        let tag = &tail[..end];
        if let (Some(name), Some(value)) = (attribute(tag, "name"), attribute(tag, "value")) {
            form.fields.insert(name, unescape(&value));
        }
        rest = &tail[end..];
    }
    form
}

fn attribute(tag: &str, name: &str) -> Option<String> {
    for quote in ['"', '\''] {
        let needle = format!("{name}={quote}");
        let mut search = tag;
        while let Some(index) = search.find(&needle) {
            let before = search[..index].chars().last();
            let after = &search[index + needle.len()..];
            if before.is_none_or(|c| c.is_whitespace()) {
                let end = after.find(quote)?;
                return Some(after[..end].to_owned());
            }
            search = after;
        }
    }
    None
}

fn unescape(text: &str) -> String {
    text.replace("&amp;", "&")
        .replace("&#x3a;", ":")
        .replace("&#x2f;", "/")
        .replace("&#x3d;", "=")
        .replace("&#x2b;", "+")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
}

/// The claims of an `id_token` the report may show: methods, level, idp and
/// lifetime. Never the subject, session or names.
#[derive(Default)]
pub struct IdTokenClaims {
    pub amr: Vec<String>,
    pub acr: Option<String>,
    pub idpid: Option<String>,
    pub lifetime_seconds: Option<i64>,
}

pub fn id_token_claims(token: &str) -> Option<IdTokenClaims> {
    let payload = token.split('.').nth(1)?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload.trim_end_matches('='))
        .ok()?;
    let value: Value = serde_json::from_slice(&bytes).ok()?;
    let amr = match value.get("amr") {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_str)
            .map(code_or_redacted)
            .collect(),
        Some(Value::String(text)) => vec![code_or_redacted(text)],
        _ => Vec::new(),
    };
    let int = |key: &str| {
        value
            .get(key)
            .and_then(|v| v.as_i64().or_else(|| v.to_string().parse().ok()))
    };
    Some(IdTokenClaims {
        amr,
        acr: value
            .get("acr")
            .and_then(Value::as_str)
            .map(code_or_redacted),
        idpid: value
            .get("idpid")
            .and_then(Value::as_str)
            .map(code_or_redacted),
        lifetime_seconds: int("exp").zip(int("iat")).map(|(exp, iat)| exp - iat),
    })
}

/// A PKCE pair (S256).
pub struct Pkce {
    pub verifier: String,
    pub challenge: String,
}

impl Pkce {
    pub fn new() -> Result<Self> {
        let verifier = random_token(32)?;
        Ok(Self {
            challenge: pkce_challenge(&verifier),
            verifier,
        })
    }
}

pub fn pkce_challenge(verifier: &str) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

/// URL-safe random text from `bytes` random bytes.
pub fn random_token(bytes: usize) -> Result<String> {
    let mut buffer = vec![0_u8; bytes];
    getrandom::fill(&mut buffer)
        .map_err(|_| Error::Protocol("the system random source failed".to_owned()))?;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(buffer))
}

/// A random version 4 UUID, the shape of the SPA's `termId`. [bank-js]
pub fn uuid_v4() -> Result<String> {
    let mut bytes = [0_u8; 16];
    getrandom::fill(&mut bytes)
        .map_err(|_| Error::Protocol("the system random source failed".to_owned()))?;
    Ok(format_uuid(bytes))
}

fn format_uuid(mut bytes: [u8; 16]) -> String {
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex = hex(&bytes);
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Percent-encodes a query value.
pub fn encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(char::from(byte));
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// `{"id_token":{...},"userinfo":{...}}`: the claims the SPA asks for on the
/// as-ext authorize call. [bank-js]
pub fn claims_parameter() -> String {
    json!({
        "id_token": {
            "auth_time": { "essential": true },
            "bpce_profile": null, "cdetab": null, "last_login": null, "pro": null,
        },
        "userinfo": {
            "apidp": null, "appid": null, "auth_time": null, "authLevel": null,
            "authMethod": null, "bpAttributeId": null, "bpce_profile": null,
            "bpce_session_id": null, "cdetab": null, "dacsId": null, "env": null,
            "idpid": null, "last_login": null, "opsId": null, "pro": null,
            "session_id": null, "userRef": null,
        }
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    const FAKE_PNG: &[u8] = b"not really a png";

    fn fake_image() -> String {
        base64::engine::general_purpose::STANDARD.encode(FAKE_PNG)
    }

    fn password_step(factor: Value) -> Value {
        json!({
            "authId": "fake-auth-id",
            "callbacks": [
                { "type": "PasswordCallback",
                  "output": [{ "name": "prompt", "value": "PASSWORD" }],
                  "input": [{ "name": "IDToken1", "value": "" }] },
                { "type": "ConfirmationCallback",
                  "output": [{ "name": "prompt", "value": "Action" },
                             { "name": "options", "value": ["submit", "cancel", "fallback"] }],
                  "input": [{ "name": "IDToken2", "value": 0 }] },
                { "type": "MetadataCallback",
                  "output": [{ "name": "data", "value": {
                      "phase": { "state": "AUTHENTICATION", "fallback": false, "retry_counter": 0 },
                      "factors": [factor],
                      "context": { "desc_key": { "term_id": "", "device_name": "Fake Device" },
                                   "texte_sms": "", "send_notif_key": "" }
                  } }] }
            ]
        })
    }

    fn fake_keypad() -> Value {
        let keys: Vec<Value> = (0..10)
            .map(|n| json!({ "id": format!("key-id-{n}"), "image": fake_image() }))
            .collect();
        json!({ "type": "password", "min_size": 8, "max_size": 8, "keyboard": keys })
    }

    fn callbacks(value: &Value) -> Callbacks {
        match parse_step(value).expect("parse the step") {
            Step::Callbacks(callbacks) => callbacks,
            Step::Success { .. } => panic!("expected callbacks"),
        }
    }

    #[test]
    fn a_password_only_step_has_no_sca_signal() {
        let step = callbacks(&password_step(fake_keypad()));
        let announced = announced(&step);
        assert_eq!(announced.factors, vec!["PASSWORD"]);
        assert_eq!(announced.keypad.len(), 10);
        assert_eq!(announced.min_size, Some(8));
        assert_eq!(announced.phase_state.as_deref(), Some("AUTHENTICATION"));
        assert_eq!(announced.options, vec!["submit", "cancel", "fallback"]);
        assert!(
            announced.sca_signals().is_empty(),
            "{:?}",
            announced.sca_signals()
        );
        assert!(
            announced
                .context_filled
                .contains(&"desc_key.device_name".to_owned())
        );
        assert!(
            announced
                .context_empty
                .contains(&"desc_key.term_id".to_owned())
        );
    }

    #[test]
    fn a_securpass_factor_is_an_sca_signal() {
        let step = callbacks(&password_step(json!({
            "type": "securpass", "asynchronousWaitingTime": 3000, "requestTimeToLive": 180
        })));
        let announced = announced(&step);
        assert_eq!(announced.factors, vec!["SECURPASS"]);
        assert_eq!(announced.polling, Some((3000, 180)));
        let signals = announced.sca_signals();
        assert!(
            signals.iter().any(|s| s.contains("SECURPASS")),
            "{signals:?}"
        );
    }

    #[test]
    fn a_password_announced_with_a_securpass_is_an_sca_signal() {
        let mut value = password_step(fake_keypad());
        value
            .pointer_mut("/callbacks/2/output/0/value/factors")
            .and_then(Value::as_array_mut)
            .expect("the fake step has factors")
            .push(json!({ "type": "SECURPASS" }));
        let announced = announced(&callbacks(&value));
        assert_eq!(announced.factors, vec!["PASSWORD", "SECURPASS"]);
        let signals = announced.sca_signals();
        assert!(
            signals.iter().any(|s| s == "factor SECURPASS"),
            "{signals:?}"
        );
        assert!(
            signals.iter().any(|s| s == "2 factors announced"),
            "{signals:?}"
        );
    }

    #[test]
    fn a_filled_notification_context_is_an_sca_signal() {
        let mut value = password_step(fake_keypad());
        *value
            .pointer_mut("/callbacks/2/output/0/value/context/send_notif_key")
            .expect("the fake step has the key") = json!("fake.notif.key");
        let announced = announced(&callbacks(&value));
        assert!(!announced.sca_signals().is_empty());
    }

    #[test]
    fn the_password_is_the_key_ids_joined_by_spaces() {
        let step = callbacks(&password_step(fake_keypad()));
        let keypad = announced(&step).keypad;
        let positions = parse_positions("1 2, 10").expect("positions");
        let value = password_value(&keypad, &positions).expect("value");
        assert_eq!(value, "key-id-0 key-id-1 key-id-9");
        assert!(password_value(&keypad, &[11]).is_err());
        assert!(password_value(&keypad, &[0]).is_err());

        let answer = password_answer(&step, &value).expect("answer");
        assert_eq!(answer["authId"], "fake-auth-id");
        assert_eq!(answer["callbacks"].as_array().map(Vec::len), Some(2));
        assert_eq!(answer["callbacks"][0]["input"][0]["value"], value.as_str());
        assert_eq!(answer["callbacks"][1]["input"][0]["value"], 0);
        assert_eq!(
            poll_answer(&step)["callbacks"].as_array().map(Vec::len),
            Some(1)
        );
    }

    #[test]
    fn keypad_images_hash_the_decoded_bytes() {
        let step = callbacks(&password_step(fake_keypad()));
        let keypad = announced(&step).keypad;
        assert_eq!(keypad[0].png, FAKE_PNG);
        assert_eq!(keypad[0].sha256(), hex(&Sha256::digest(FAKE_PNG)));
    }

    #[test]
    fn a_session_answer_is_a_success() {
        let value = json!({ "tokenId": "fake", "successUrl": "https://fake.banquepopulaire.fr/x", "realm": "/idp" });
        assert!(matches!(
            parse_step(&value).expect("parse"),
            Step::Success {
                success_url: Some(_)
            }
        ));
        assert!(parse_step(&json!({ "code": 401 })).is_err());
    }

    #[test]
    fn the_public_configuration_is_read_by_key() {
        let text = json!({
            "#ANO_TOKEN_URL#": "https://ano.fake.banquepopulaire.fr/token",
            "#ANO_CLIENT_ID#": "fake-ano",
            "#ANO_RS_URL#": "https://rs-ano.fake.banquepopulaire.fr",
            "#AUTH_AS_URL#": "https://as.fake.banquepopulaire.fr",
            "#AUTHORIZE_AS_PATH#": "/api/oauth/v2/authorize",
            "#AUTH_RS_URL#": "https://rs.fake.banquepopulaire.fr/bapi",
            "#IAG_BASE_URL#": "https://{0}-auth-iag.banquepopulaire.fr",
            "#JWE_FACTORY_API_KEY#": "fake-key",
            "#RIA_IAG_CLIENT_ID#": "fake-ria"
        })
        .to_string();
        let config = BankConfig::parse(&text).expect("parse");
        assert_eq!(
            config.iag("99999"),
            "https://99999-auth-iag.banquepopulaire.fr"
        );
        assert_eq!(config.rs_ext_origin(), "https://rs.fake.banquepopulaire.fr");
        assert!(BankConfig::parse("{}").is_err());
    }

    #[test]
    fn routing_and_user_check_answers_are_read() {
        let routing = parse_routing(&json!({ "characteristics": {
            "userCode": "FAKEUSER", "bankId": "99999", "numberCode": "",
            "subscribeTypeItems": [{ "code": "1" }]
        }}));
        assert_eq!(routing.user_code.as_deref(), Some("FAKEUSER"));
        assert_eq!(routing.subscribe_types, vec!["1"]);
        assert_eq!(
            idp_type(&json!({ "userCheck": { "characteristics": { "idpType": "IAG" } } })),
            Some("IAG".to_owned())
        );
        assert_eq!(
            identification_routing_body("FAKEUSER", "99999")["characteristics"]["userCode"],
            "FAKEUSER"
        );
    }

    #[test]
    fn the_form_post_page_is_parsed() {
        let html = r#"<html><body onload="document.forms[0].submit()">
            <form method="post" action="https&#x3a;&#x2f;&#x2f;www.fake.banquepopulaire.fr&#x2f;cb">
            <input type="hidden" name="code" value="fake-code"/>
            <input type="hidden" name="id_token" value="a.b.c"/>
            <input type="hidden" name="state" value="fake-state"/>
            </form></body></html>"#;
        let form = parse_form_post(html);
        assert_eq!(
            form.action.as_deref(),
            Some("https://www.fake.banquepopulaire.fr/cb")
        );
        assert_eq!(
            form.fields.get("code").map(String::as_str),
            Some("fake-code")
        );
        assert_eq!(form.fields.len(), 3);
    }

    #[test]
    fn id_token_claims_keep_methods_only() {
        let payload = json!({
            "sub": "fake-subject", "amr": ["urn:bpce:amr:password"], "acr": "urn:bpce:acr:sso",
            "idpid": "IAG", "iat": 1000, "exp": 15400
        });
        let token = format!(
            "e30.{}.sig",
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(payload.to_string())
        );
        let claims = id_token_claims(&token).expect("claims");
        assert_eq!(claims.amr, vec!["urn:bpce:amr:password"]);
        assert_eq!(claims.idpid.as_deref(), Some("IAG"));
        assert_eq!(claims.lifetime_seconds, Some(14400));
    }

    #[test]
    fn pkce_and_uuid_have_the_right_shape() {
        // RFC 7636, appendix B verifier; checked against Python hashlib.
        assert_eq!(
            pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
        let uuid = format_uuid([0xff; 16]);
        assert_eq!(uuid, "ffffffff-ffff-4fff-bfff-ffffffffffff");
        assert_eq!(uuid_v4().expect("uuid").len(), 36);
    }

    #[test]
    fn only_bank_hosts_over_https_are_allowed() {
        use solde_connector_sdk::http::Url;
        let ok = Url::parse("https://10207-auth-iag.banquepopulaire.fr/am").expect("url");
        let plain = Url::parse("http://www.banquepopulaire.fr/").expect("url");
        let other = Url::parse("https://banquepopulaire.fr.example.org/").expect("url");
        assert!(host_allowed(&ok));
        assert!(!host_allowed(&plain));
        assert!(!host_allowed(&other));
    }

    #[test]
    fn free_text_is_withheld() {
        assert_eq!(code_or_redacted("PASSWORD"), "PASSWORD");
        assert_eq!(code_or_redacted("Jane Doe"), "(withheld)");
    }
}
