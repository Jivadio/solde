// SPDX-License-Identifier: AGPL-3.0-or-later
//! What the connector knows about the bank's login protocol, as pure
//! functions: the public configuration file, the request bodies, the
//! ForgeRock steps and what they announce, the virtual keypad, and the
//! `form_post` page at the end of the tree.
//!
//! Every fact comes from the S2 study (`docs/spikes/S2-banque-populaire.md`)
//! and its probe (`spikes/banque-populaire/`); the protocol notes are in
//! `docs/connectors/banque-populaire/protocol.md`. Nothing here is copied
//! from Woob or picsou.

use std::collections::BTreeMap;

use serde_json::{Value, json};
use solde_connector_sdk::ConnectorError;
use solde_connector_sdk::crypto;
use solde_connector_sdk::http::Url;

/// The login web app's public configuration: client ids and host names.
/// Read at every login, so the repository holds none of its values and the
/// connector follows the bank when it rotates them.
pub const CONFIG_URL: &str =
    "https://www.icgauth.banquepopulaire.fr/se-connecter/assets/xld-keys.json";

/// The only domain the connector talks to.
pub const ALLOWED_DOMAIN: &str = "banquepopulaire.fr";

/// `typ_srv` of the IAG transaction: a personal account.
pub const SERVICE_TYPE: &str = "part";
/// `enseigne` of the IAG transaction.
pub const BRAND: &str = "BP";
/// Where the authenticated authorization server sends its code back: the
/// customer area. Only the `code` parameter of the redirect is read; the page
/// is never loaded.
pub const CONTINUE_URL: &str = "https://www.banquepopulaire.fr/espace-client/";
/// The PFM transactions endpoint, on the data host.
pub const PFM_PATH: &str = "/bapi/pfm/user/v1.1/transactions";
/// The synthesis query of the customer area.
pub const SYNTHESIS_QUERY: &str =
    "pfmCharacteristicsIndicator=true&productFamilyPFM=1,2,3,4,6,7,17,18,20,19";

/// `true` for `https://banquepopulaire.fr` and any `https://*.banquepopulaire.fr`.
pub fn host_allowed(url: &Url) -> bool {
    if url.scheme() != "https" {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host.to_ascii_lowercase();
    host == ALLOWED_DOMAIN || host.ends_with(&format!(".{ALLOWED_DOMAIN}"))
}

/// Parses a URL the connector built or the bank sent, and refuses any host
/// outside the allow-list: the bank's answers decide where the next request
/// goes, so every one of them is checked.
pub fn bank_url(text: &str) -> Result<Url, ConnectorError> {
    let url = Url::parse(text).map_err(|_| ConnectorError::broken("an invalid bank URL"))?;
    if !host_allowed(&url) {
        return Err(ConnectorError::broken(
            "a bank URL outside https://*.banquepopulaire.fr",
        ));
    }
    Ok(url)
}

/// The 5-digit public code of a regional bank (`cdetab`), checked before it
/// becomes part of a host name.
pub fn valid_region(region: &str) -> Result<String, ConnectorError> {
    let region = region.trim();
    if region.len() == 5 && region.bytes().all(|b| b.is_ascii_digit()) {
        Ok(region.to_owned())
    } else {
        Err(ConnectorError::broken(
            "the regional bank code must be 5 digits",
        ))
    }
}

/// The entries of the public configuration the connector needs.
pub struct BankConfig {
    pub ano_token_url: Url,
    pub ano_client_id: String,
    /// The anonymous data host, without the `/bapi` prefix.
    pub ano_rs_url: String,
    pub auth_as_url: String,
    pub authorize_as_path: String,
    /// The authenticated data host, `/bapi` prefix included.
    pub auth_rs_url: String,
    /// `https://{0}-auth-iag.banquepopulaire.fr`: `{0}` is the regional code.
    pub iag_base_url: String,
    pub jwe_factory_api_key: String,
    /// The client the customer area uses with an IAG `id_token_hint`.
    pub ria_iag_client_id: String,
}

impl BankConfig {
    /// Reads `xld-keys.json` (`"#KEY#": "value"` pairs) and checks that every
    /// host it names is on the allow-list.
    pub fn parse(value: &Value) -> Result<Self, ConnectorError> {
        let get = |key: &str| -> Result<String, ConnectorError> {
            value
                .get(format!("#{key}#"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|entry| !entry.is_empty())
                .map(str::to_owned)
                .ok_or_else(|| {
                    ConnectorError::broken(format!("the public configuration has no {key} entry"))
                })
        };
        let config = Self {
            ano_token_url: bank_url(&get("ANO_TOKEN_URL")?)?,
            ano_client_id: get("ANO_CLIENT_ID")?,
            ano_rs_url: get("ANO_RS_URL")?.trim_end_matches('/').to_owned(),
            auth_as_url: get("AUTH_AS_URL")?.trim_end_matches('/').to_owned(),
            authorize_as_path: get("AUTHORIZE_AS_PATH")?,
            auth_rs_url: get("AUTH_RS_URL")?.trim_end_matches('/').to_owned(),
            iag_base_url: get("IAG_BASE_URL")?.trim_end_matches('/').to_owned(),
            jwe_factory_api_key: get("JWE_FACTORY_API_KEY")?,
            ria_iag_client_id: get("RIA_IAG_CLIENT_ID")?,
        };
        if !config.iag_base_url.contains("{0}") {
            return Err(ConnectorError::broken(
                "the IAG host has no place for the regional code",
            ));
        }
        for host in [
            &config.ano_rs_url,
            &config.auth_as_url,
            &config.auth_rs_url,
            &config.iag("00000"),
        ] {
            bank_url(host)?;
        }
        Ok(config)
    }

    /// The IAG host of one regional bank. `region` is checked by
    /// [`valid_region`] first.
    pub fn iag(&self, region: &str) -> String {
        self.iag_base_url.replace("{0}", region)
    }

    /// The authenticated data host, without the `/bapi` prefix.
    pub fn rs_ext_origin(&self) -> &str {
        self.auth_rs_url.trim_end_matches("/bapi")
    }
}

/// `POST bapi/user/v1/users/identificationRouting` body.
pub fn identification_routing_body(identifier: &str, region: &str) -> Value {
    json!({
        "characteristics": {
            "bankId": region,
            "iTEntityType": { "code": "03", "label": "BP" },
            "numberCode": "",
            "subscribeTypeItems": [],
            "userCode": identifier,
        }
    })
}

/// What the routing answer says: the login the IAG tree expects, and the
/// subscription type for the IdP check.
pub struct Routing {
    pub user_code: Option<String>,
    pub subscribe_type: Option<String>,
}

pub fn parse_routing(value: &Value) -> Routing {
    let characteristics = value.get("characteristics").unwrap_or(&Value::Null);
    Routing {
        user_code: characteristics
            .get("userCode")
            .and_then(Value::as_str)
            .filter(|code| !code.is_empty())
            .map(str::to_owned),
        subscribe_type: characteristics
            .get("subscribeTypeItems")
            .and_then(Value::as_array)
            .and_then(|items| items.first())
            .and_then(|item| item.get("code"))
            .and_then(Value::as_str)
            .map(str::to_owned),
    }
}

/// `POST bapi/authenticationSetting/v1/idps/userCheck` body.
pub fn user_check_body(user_code: &str, region: &str, subscribe_type: &str) -> Value {
    json!({
        "characteristics": {
            "subscribeType": { "code": subscribe_type },
            "userId": { "entityCode": region, "id": user_code },
        }
    })
}

/// `userCheck.characteristics.idpType` (`IAG` on the current stack).
pub fn idp_type(value: &Value) -> Option<String> {
    value
        .pointer("/userCheck/characteristics/idpType")
        .and_then(|idp| match idp {
            Value::String(text) => Some(text.clone()),
            Value::Object(map) => map.get("code").and_then(Value::as_str).map(str::to_owned),
            _ => None,
        })
}

/// The kind of IAG transaction.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Act {
    /// The interactive tree: password, maybe a Sécur'Pass.
    Auth,
    /// The silent tree: a new token from the session cookie alone.
    Sso,
}

impl Act {
    fn typ_act(self) -> &'static str {
        match self {
            Self::Auth => "auth",
            Self::Sso => "sso",
        }
    }

    /// `authIndexValue` of the ForgeRock tree.
    pub fn tree(self) -> &'static str {
        match self {
            Self::Auth => "authent",
            Self::Sso => "sso",
        }
    }
}

/// `POST {iag}/authorize/generate/{key}` body; the bank encrypts it into the
/// JWE `request` object of the authorize URL.
pub fn generate_body(
    act: Act,
    code_challenge: &str,
    region: &str,
    login: &str,
) -> Result<Value, ConnectorError> {
    Ok(json!({
        "code_challenge": code_challenge,
        "context_metadata": {
            "bpce_bank_id": region,
            "bpce_media": "web",
            "bpce_request_metadata": { "desc_key": { "typ_tech": "out-band" } },
            "bpce_session_id": crypto::random_token(24)?,
            "nonce": crypto::random_token(16)?,
            "state": crypto::random_token(16)?,
        },
        "enseigne": BRAND,
        "login": login,
        "response_mode": "form_post",
        "typ_act": act.typ_act(),
        "typ_srv": SERVICE_TYPE,
    }))
}

/// The generate answer: where to go next.
pub struct Generated {
    pub client_id: String,
    pub authorize: String,
    pub authenticate_url: Option<String>,
}

pub fn parse_generated(value: &Value) -> Result<Generated, ConnectorError> {
    let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_owned);
    Ok(Generated {
        client_id: text("client_id")
            .ok_or_else(|| ConnectorError::broken("the generate answer has no client_id"))?,
        authorize: text("authorize")
            .ok_or_else(|| ConnectorError::broken("the generate answer has no authorize URL"))?,
        authenticate_url: text("authenticate_url"),
    })
}

/// One ForgeRock step: callbacks to answer, or a session.
pub enum Step {
    Callbacks(Callbacks),
    Success { success_url: Option<String> },
}

/// A callbacks step, kept as JSON so it can be sent back as received.
pub struct Callbacks {
    pub auth_id: String,
    pub callbacks: Vec<Value>,
}

pub fn parse_step(value: &Value) -> Result<Step, ConnectorError> {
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
        .ok_or_else(|| ConnectorError::broken("the step has neither tokenId nor authId"))?;
    let callbacks = value
        .get("callbacks")
        .and_then(Value::as_array)
        .cloned()
        .ok_or_else(|| ConnectorError::broken("the step has an authId but no callbacks"))?;
    Ok(Step::Callbacks(Callbacks {
        auth_id: auth_id.to_owned(),
        callbacks,
    }))
}

/// A key of the virtual keypad: its opaque id, and the SHA-256 (hex) of its
/// decoded image, `None` when the image is not base64.
pub struct Key {
    pub id: String,
    pub fingerprint: Option<String>,
}

/// What a step announces, read from its `MetadataCallback`. No value that
/// could identify the user is kept.
#[derive(Default)]
pub struct Announced {
    pub callback_types: Vec<String>,
    /// `factors[].type`, upper-cased (`PASSWORD`, `SECURPASS`, `SMS`...).
    pub factors: Vec<String>,
    pub phase_state: Option<String>,
    pub min_size: Option<u64>,
    pub max_size: Option<u64>,
    pub keypad: Vec<Key>,
    /// `(asynchronousWaitingTime ms, requestTimeToLive s)` of an app
    /// validation.
    pub polling: Option<(u64, u64)>,
    /// Names of `context` entries holding a non-empty value (never the values).
    pub context_filled: Vec<String>,
}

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
    /// Why this step is not "the password and nothing else", empty when it
    /// is. An unattended re-login sends the password only when this is
    /// empty: an unknown callback, a factor other than `PASSWORD`, a polling
    /// validation, an SCA-like phase or a filled notification context all
    /// stop it before the password.
    pub fn sca_signals(&self) -> Vec<String> {
        let mut signals = Vec::new();
        if self.factors.is_empty() {
            signals.push("no factor announced".to_owned());
        }
        for factor in &self.factors {
            if factor != "PASSWORD" {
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
            signals.push("an asynchronous validation is announced".to_owned());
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

    /// The first announced factor.
    pub fn first_factor(&self) -> Option<&str> {
        self.factors.first().map(String::as_str)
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
        out.callback_types.push(code_or_redacted(kind));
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
            filled(context, "", &mut out.context_filled);
        }
    }
    out
}

fn filled(map: &serde_json::Map<String, Value>, prefix: &str, out: &mut Vec<String>) {
    for (name, value) in map {
        let path = format!("{prefix}{name}");
        match value {
            Value::Object(inner) => filled(inner, &format!("{path}."), out),
            Value::Null => {}
            Value::String(text) if text.is_empty() => {}
            Value::Array(items) if items.is_empty() => {}
            _ => out.push(path),
        }
    }
}

fn number(value: &Value, key: &str) -> Option<u64> {
    match value.get(key)? {
        Value::Number(number) => number.as_u64(),
        Value::String(text) => text.parse().ok(),
        _ => None,
    }
}

/// Keeps a value only when it looks like a protocol code (`PASSWORD`,
/// `AUTHENTICATION`), never free text: safe in an error message.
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
            let image = key.get("image").and_then(Value::as_str).unwrap_or_default();
            // `data:image/png;base64,....` or bare base64.
            let image = image.rsplit_once(',').map_or(image, |(_, data)| data);
            Some(Key {
                id: id.to_owned(),
                fingerprint: crypto::base64_decode(image)
                    .filter(|bytes| !bytes.is_empty())
                    .map(|bytes| crypto::hex(&crypto::sha256(&bytes))),
            })
        })
        .collect()
}

/// The answer to a password step: the callbacks as received, with the
/// password callback filled in. The `ConfirmationCallback` keeps the default
/// the server put in it (the login app only changes it to cancel, fall back
/// or ask for the audio keypad).
pub fn password_answer(step: &Callbacks, password: &str) -> Result<Value, ConnectorError> {
    let mut found = false;
    let mut callbacks = Vec::new();
    for callback in &step.callbacks {
        match callback.get("type").and_then(Value::as_str) {
            Some("PasswordCallback") => {
                let mut answer = callback.clone();
                let input = answer
                    .pointer_mut("/input/0/value")
                    .ok_or_else(|| ConnectorError::broken("the PasswordCallback has no input"))?;
                *input = Value::String(password.to_owned());
                callbacks.push(answer);
                found = true;
            }
            Some("ConfirmationCallback") => callbacks.push(callback.clone()),
            _ => {}
        }
    }
    if !found {
        return Err(ConnectorError::broken("the step has no PasswordCallback"));
    }
    Ok(json!({ "authId": step.auth_id, "callbacks": callbacks }))
}

/// The polling answer of an app validation: the confirmation callback
/// alone, as received.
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

/// The `form_post` page IAG answers at the end of a tree: its action and its
/// hidden inputs (`code`, `id_token`, `state`).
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
            if before.is_none_or(char::is_whitespace) {
                let end = after.find(quote)?;
                return Some(after[..end].to_owned());
            }
            search = after;
        }
    }
    None
}

fn unescape(text: &str) -> String {
    text.replace("&#x3a;", ":")
        .replace("&#x2f;", "/")
        .replace("&#x3d;", "=")
        .replace("&#x2b;", "+")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

/// `{"id_token":{...},"userinfo":{...}}`: the claims the customer area asks
/// for on the authenticated authorize call.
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

    fn password_step(factor: Value) -> Value {
        json!({
            "authId": "fake-auth-id",
            "callbacks": [
                { "type": "PasswordCallback",
                  "output": [{ "name": "prompt", "value": "PASSWORD" }],
                  "input": [{ "name": "IDToken1", "value": "" }] },
                { "type": "ConfirmationCallback",
                  "output": [{ "name": "options", "value": ["submit", "cancel"] }],
                  "input": [{ "name": "IDToken2", "value": 0 }] },
                { "type": "MetadataCallback",
                  "output": [{ "name": "data", "value": {
                      "phase": { "state": "AUTHENTICATION" },
                      "factors": [factor],
                      "context": { "desc_key": { "device_name": "Fake Device" }, "send_notif_key": "" }
                  } }] }
            ]
        })
    }

    fn keypad_factor() -> Value {
        let keys: Vec<Value> = (0..10)
            .map(|n| json!({ "id": format!("key-{n}"), "image": "ZmFrZQ==" }))
            .collect();
        json!({ "type": "password", "min_size": 8, "max_size": 8, "keyboard": keys })
    }

    fn callbacks(value: &Value) -> Callbacks {
        match parse_step(value).expect("a step") {
            Step::Callbacks(callbacks) => callbacks,
            Step::Success { .. } => panic!("expected callbacks"),
        }
    }

    #[test]
    fn a_password_only_step_has_no_signal() {
        let announced = announced(&callbacks(&password_step(keypad_factor())));
        assert_eq!(announced.factors, ["PASSWORD"]);
        assert_eq!(announced.keypad.len(), 10);
        assert_eq!(
            announced.keypad[0].fingerprint.as_deref(),
            Some(crypto::hex(&crypto::sha256(b"fake")).as_str())
        );
        assert_eq!((announced.min_size, announced.max_size), (Some(8), Some(8)));
        assert!(announced.sca_signals().is_empty());
    }

    #[test]
    fn anything_but_the_password_alone_is_a_signal() {
        let securpass = announced(&callbacks(&password_step(json!({
            "type": "securpass", "asynchronousWaitingTime": 2000, "requestTimeToLive": 120
        }))));
        assert_eq!(securpass.polling, Some((2000, 120)));
        assert!(!securpass.sca_signals().is_empty());

        let mut both = password_step(keypad_factor());
        both.pointer_mut("/callbacks/2/output/0/value/factors")
            .and_then(Value::as_array_mut)
            .expect("factors")
            .push(json!({ "type": "SECURPASS" }));
        assert!(!announced(&callbacks(&both)).sca_signals().is_empty());

        let mut notified = password_step(keypad_factor());
        *notified
            .pointer_mut("/callbacks/2/output/0/value/context/send_notif_key")
            .expect("context") = json!("fake.key");
        assert!(!announced(&callbacks(&notified)).sca_signals().is_empty());

        let mut unknown = password_step(keypad_factor());
        unknown
            .pointer_mut("/callbacks")
            .and_then(Value::as_array_mut)
            .expect("callbacks")
            .push(json!({ "type": "TextOutputCallback" }));
        assert!(!announced(&callbacks(&unknown)).sca_signals().is_empty());
    }

    #[test]
    fn the_password_answer_fills_the_password_callback_only() {
        let step = callbacks(&password_step(keypad_factor()));
        // Generated: no literal credentials in the code.
        let typed = solde_connector_sdk::crypto::uuid_v4().expect("random");
        let answer = password_answer(&step, &typed).expect("answer");
        assert_eq!(answer["authId"], "fake-auth-id");
        assert_eq!(answer["callbacks"].as_array().map(Vec::len), Some(2));
        assert_eq!(
            answer["callbacks"][0]["input"][0]["value"].as_str(),
            Some(typed.as_str())
        );
        assert_eq!(answer["callbacks"][1]["input"][0]["value"], 0);
        assert_eq!(
            poll_answer(&step)["callbacks"].as_array().map(Vec::len),
            Some(1)
        );
    }

    #[test]
    fn a_session_answer_is_a_success() {
        assert!(matches!(
            parse_step(&json!({ "tokenId": "x", "successUrl": "https://a.banquepopulaire.fr/" })),
            Ok(Step::Success {
                success_url: Some(_)
            })
        ));
        assert!(parse_step(&json!({ "code": 401 })).is_err());
    }

    #[test]
    fn the_configuration_is_read_by_key_and_checked() {
        let mut value = json!({
            "#ANO_TOKEN_URL#": "https://as-ano.test.banquepopulaire.fr/api/oauth/v2/token",
            "#ANO_CLIENT_ID#": "fake-ano",
            "#ANO_RS_URL#": "https://rs-ano.test.banquepopulaire.fr",
            "#AUTH_AS_URL#": "https://as-ext.test.banquepopulaire.fr",
            "#AUTHORIZE_AS_PATH#": "/api/oauth/v2/authorize",
            "#AUTH_RS_URL#": "https://rs-ext.test.banquepopulaire.fr/bapi",
            "#IAG_BASE_URL#": "https://{0}-auth-iag.banquepopulaire.fr",
            "#JWE_FACTORY_API_KEY#": "fake-key",
            "#RIA_IAG_CLIENT_ID#": "fake-ria"
        });
        let config = BankConfig::parse(&value).expect("config");
        assert_eq!(
            config.iag("99999"),
            "https://99999-auth-iag.banquepopulaire.fr"
        );
        assert_eq!(
            config.rs_ext_origin(),
            "https://rs-ext.test.banquepopulaire.fr"
        );
        value["#AUTH_RS_URL#"] = json!("https://rs-ext.example.org/bapi");
        assert!(BankConfig::parse(&value).is_err());
        assert!(BankConfig::parse(&json!({})).is_err());
    }

    #[test]
    fn hosts_and_regions_are_checked() {
        assert!(bank_url("https://12345-auth-iag.banquepopulaire.fr/am").is_ok());
        assert!(bank_url("http://www.banquepopulaire.fr/").is_err());
        assert!(bank_url("https://banquepopulaire.fr.example.org/").is_err());
        assert_eq!(valid_region(" 12345 ").expect("region"), "12345");
        assert!(valid_region("1234").is_err());
        assert!(valid_region("12a45").is_err());
        assert!(valid_region("evil.example.org/x").is_err());
    }

    #[test]
    fn the_form_post_page_is_parsed() {
        let html = r#"<form method="post" action="https&#x3a;&#x2f;&#x2f;www.test.banquepopulaire.fr&#x2f;cb">
            <input type="hidden" name="code" value="fake-code"/>
            <input type="hidden" name="state" value="fake-state"/></form>"#;
        let form = parse_form_post(html);
        assert_eq!(
            form.action.as_deref(),
            Some("https://www.test.banquepopulaire.fr/cb")
        );
        assert_eq!(
            form.fields.get("code").map(String::as_str),
            Some("fake-code")
        );
    }

    #[test]
    fn routing_and_user_check_are_read() {
        let routing = parse_routing(&json!({ "characteristics": {
            "userCode": "FAKEUSER", "subscribeTypeItems": [{ "code": "1" }]
        }}));
        assert_eq!(routing.user_code.as_deref(), Some("FAKEUSER"));
        assert_eq!(routing.subscribe_type.as_deref(), Some("1"));
        assert_eq!(
            idp_type(
                &json!({ "userCheck": { "characteristics": { "idpType": { "code": "IAG" } } } })
            ),
            Some("IAG".to_owned())
        );
        assert_eq!(code_or_redacted("Jane Doe"), "(withheld)");
    }
}
