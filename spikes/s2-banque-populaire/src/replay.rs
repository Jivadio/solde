//! The session replay chain and the data calls, over the SDK `HttpClient`.
//!
//! Chain (clean-room, from the protocol notes in `docs/spikes/S2-banque-populaire.md`):
//! authorize -> AuthnRequest (the session-validity signal) -> consume -> token.
//! Nothing here logs a body, a header or a URL; errors carry fixed codes only.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::Value;
use sha2::{Digest, Sha256};
use solde_connector_sdk::http::{HttpClient, HttpRequest, HttpResponse, Url};
use solde_connector_sdk::{ConnectorError, SecretString};

use crate::site::Site;

pub const AUTHN_SUCCESS: &str = "AUTHENTICATION_SUCCESS";
const MAX_TOKEN_LIFETIME_SECS: f64 = 3600.0;
const SYNTHESIS_QUERY: [(&str, &str); 2] = [
    ("pfmCharacteristicsIndicator", "true"),
    ("productFamilyPFM", "1,2,3,4,6,7,17,18,20,19"),
];
const PAGE_SIZE: &str = "50";
pub const MAX_PAGES_PER_ACCOUNT: usize = 60;

/// Stable, secret-free failure codes. They are what the report records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplayError {
    /// The bank no longer accepts the SSO session (needs a new login).
    SessionExpired,
    /// A URL left the allow-list; nothing was sent to it.
    HostNotAllowed,
    /// A step answered something unexpected; the step name is fixed text.
    Upstream(&'static str),
    /// The shape of an answer changed.
    FormatChanged(&'static str),
    /// Transport failure (no detail kept: errors can embed URLs).
    Network,
}

impl ReplayError {
    pub fn code(&self) -> String {
        match self {
            Self::SessionExpired => "SESSION_EXPIRED".into(),
            Self::HostNotAllowed => "HOST_NOT_ALLOWED".into(),
            Self::Upstream(step) => format!("UPSTREAM_UNAVAILABLE:{step}"),
            Self::FormatChanged(what) => format!("UPSTREAM_FORMAT_CHANGED:{what}"),
            Self::Network => "NETWORK".into(),
        }
    }
}

impl From<ConnectorError> for ReplayError {
    fn from(_: ConnectorError) -> Self {
        Self::Network
    }
}

/// One cookie handed over by the login driver.
pub struct SessionCookie {
    pub name: String,
    pub value: SecretString,
    pub domain: String,
}

/// What the login leaves behind: cookies and the captured authorize query.
/// Holds secrets: no `Debug`, no `Clone`, never written to disk.
pub struct SessionState {
    pub cookies: Vec<SessionCookie>,
    pub authorize_params: BTreeMap<String, SecretString>,
}

/// A bearer token and its lifetime.
pub struct Token {
    pub access_token: SecretString,
    pub expires_in: f64,
}

fn s256(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

fn random_token(bytes: usize) -> Result<String, ReplayError> {
    let mut buf = vec![0u8; bytes];
    getrandom::fill(&mut buf).map_err(|_| ReplayError::Network)?;
    Ok(URL_SAFE_NO_PAD.encode(buf))
}

fn domain_matches(cookie_domain: &str, host: &str) -> bool {
    let d = cookie_domain.trim_start_matches('.');
    host == d || host.ends_with(&format!(".{d}"))
}

/// The replay client: the allow-list, a small cookie jar, the SDK client.
pub struct Replayer<'a> {
    site: &'a Site,
    http: HttpClient,
    jar: Mutex<Vec<(String, String, SecretString)>>, // (domain, name, value)
}

impl<'a> Replayer<'a> {
    pub fn new(site: &'a Site, http: HttpClient, state: &SessionState) -> Self {
        let jar = state
            .cookies
            .iter()
            .map(|c| {
                (
                    c.domain.clone(),
                    c.name.clone(),
                    SecretString::new(c.value.expose()),
                )
            })
            .collect();
        Self {
            site,
            http,
            jar: Mutex::new(jar),
        }
    }

    /// Resolves a bank-supplied URL (absolute, or relative to `base`) and checks the allow-list.
    fn allowed(&self, base: &Url, raw: &str) -> Result<Url, ReplayError> {
        let url = base.join(raw).map_err(|_| ReplayError::HostNotAllowed)?;
        if self.site.is_allowed(&url) {
            Ok(url)
        } else {
            Err(ReplayError::HostNotAllowed)
        }
    }

    fn cookie_header(&self, host: &str) -> String {
        let jar = self.jar.lock().unwrap_or_else(|e| e.into_inner());
        jar.iter()
            .filter(|(d, _, _)| d.is_empty() || self.site.is_local() || domain_matches(d, host))
            .map(|(_, n, v)| format!("{n}={}", v.expose()))
            .collect::<Vec<_>>()
            .join("; ")
    }

    fn absorb_set_cookie(&self, host: &str, resp: &HttpResponse) {
        let mut jar = self.jar.lock().unwrap_or_else(|e| e.into_inner());
        for line in resp.header_all("set-cookie") {
            let Some((pair, _)) = line.split_once(';').or(Some((line, ""))) else {
                continue;
            };
            let Some((name, value)) = pair.split_once('=') else {
                continue;
            };
            jar.retain(|(_, n, _)| n != name.trim());
            jar.push((
                host.to_owned(),
                name.trim().to_owned(),
                SecretString::new(value.trim()),
            ));
        }
    }

    async fn send(
        &self,
        url: &Url,
        method_post: bool,
        form: Option<&[(&str, &str)]>,
        bearer: Option<&str>,
    ) -> Result<HttpResponse, ReplayError> {
        let host = url.host_str().unwrap_or_default().to_owned();
        let mut req = if method_post {
            HttpRequest::post(url.clone())
        } else {
            HttpRequest::get(url.clone())
        };
        req = req.header("accept", "application/json, text/plain, */*");
        let cookies = self.cookie_header(&host);
        if !cookies.is_empty() {
            req = req.header("cookie", &cookies);
        }
        if let Some(pairs) = form {
            req = req.form(pairs);
        } else if method_post {
            req = req.body("application/x-www-form-urlencoded", Vec::new());
        }
        if let Some(token) = bearer {
            req = req.bearer(token);
        }
        let resp = self.http.send(req).await?;
        self.absorb_set_cookie(&host, &resp);
        Ok(resp)
    }

    /// POST the AuthnRequest, following at most one 303 on the same host.
    async fn send_authn(&self, url: &Url, saml_request: &str) -> Result<HttpResponse, ReplayError> {
        let resp = self
            .send(url, true, Some(&[("SAMLRequest", saml_request)]), None)
            .await?;
        if resp.status() != 303 {
            return Ok(resp);
        }
        let location = resp
            .header("location")
            .ok_or(ReplayError::Upstream("authn-redirect"))?
            .to_owned();
        let target = url
            .join(&location)
            .map_err(|_| ReplayError::HostNotAllowed)?;
        if target.scheme() != url.scheme()
            || target.host_str() != url.host_str()
            || !self.site.is_allowed(&target)
        {
            return Err(ReplayError::HostNotAllowed);
        }
        let second = self.send(&target, false, None, None).await?;
        if (300..400).contains(&second.status()) {
            return Err(ReplayError::Upstream("authn-redirect-twice"));
        }
        Ok(second)
    }

    /// authorize -> AuthnRequest -> consume -> token.
    pub async fn token(&self, state: &SessionState) -> Result<Token, ReplayError> {
        let verifier = random_token(48)?;
        let mut authorize = self.site.authorize_url.clone();
        {
            let mut q = authorize.query_pairs_mut();
            for (k, v) in &state.authorize_params {
                q.append_pair(k, v.expose());
            }
            q.append_pair("code_challenge", &s256(&verifier));
            q.append_pair("code_challenge_method", "S256");
            q.append_pair("nonce", &random_token(24)?);
        }
        let client_id = state
            .authorize_params
            .get("client_id")
            .ok_or(ReplayError::FormatChanged("no-client-id"))?;
        let redirect_uri = state
            .authorize_params
            .get("redirect_uri")
            .ok_or(ReplayError::FormatChanged("no-redirect-uri"))?;

        // 1. authorize
        let resp = self.send(&authorize, true, None, None).await?;
        let body: Value = resp
            .json()
            .map_err(|_| ReplayError::Upstream("authorize"))?;
        if resp.status() != 200 {
            return Err(ReplayError::Upstream("authorize"));
        }
        let saml_request = body["parameters"]["SAMLRequest"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or(ReplayError::Upstream("authorize-no-saml"))?;
        let authn_url = self.allowed(
            &authorize,
            body["action"]
                .as_str()
                .ok_or(ReplayError::Upstream("authorize-no-action"))?,
        )?;

        // 2. AuthnRequest: the status is the session-validity signal.
        let resp = self.send_authn(&authn_url, saml_request).await?;
        if matches!(resp.status(), 401 | 403) {
            return Err(ReplayError::SessionExpired);
        }
        if resp.status() != 200 {
            return Err(ReplayError::Upstream("authn"));
        }
        let authn: Value = resp.json().map_err(|_| ReplayError::SessionExpired)?;
        let response = &authn["response"];
        if response["status"].as_str() != Some(AUTHN_SUCCESS) {
            return Err(ReplayError::SessionExpired);
        }
        let consume_raw = response["saml2_post"]["action"]
            .as_str()
            .ok_or(ReplayError::SessionExpired)?;
        let saml_response = response["saml2_post"]["samlResponse"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or(ReplayError::SessionExpired)?;
        let consume_url = self.allowed(&authn_url, consume_raw)?;

        // 3. consume
        let resp = self
            .send(
                &consume_url,
                true,
                Some(&[("SAMLResponse", saml_response)]),
                None,
            )
            .await?;
        let body: Value = resp.json().map_err(|_| ReplayError::Upstream("consume"))?;
        let code = body["parameters"]["code"]
            .as_str()
            .filter(|s| !s.is_empty())
            .filter(|_| resp.status() == 200)
            .ok_or(ReplayError::Upstream("consume"))?;

        // 4. token
        let resp = self
            .send(
                &self.site.token_url,
                true,
                Some(&[
                    ("grant_type", "authorization_code"),
                    ("client_id", client_id.expose()),
                    ("code", code),
                    ("code_verifier", &verifier),
                    ("redirect_uri", redirect_uri.expose()),
                ]),
                None,
            )
            .await?;
        let body: Value = resp.json().map_err(|_| ReplayError::Upstream("token"))?;
        let access = body["access_token"].as_str().filter(|s| !s.is_empty());
        let expires = body["expires_in"].as_f64();
        let bearer_type = body["token_type"]
            .as_str()
            .is_some_and(|t| t.eq_ignore_ascii_case("bearer"));
        match (resp.status(), access, expires) {
            (200, Some(token), Some(expires_in))
                if bearer_type && expires_in > 0.0 && expires_in <= MAX_TOKEN_LIFETIME_SECS =>
            {
                Ok(Token {
                    access_token: SecretString::new(token),
                    expires_in,
                })
            }
            _ => Err(ReplayError::Upstream("token")),
        }
    }

    async fn get_json(&self, url: &Url, token: &Token) -> Result<Value, ReplayError> {
        let resp = self
            .send(url, false, None, Some(token.access_token.expose()))
            .await?;
        match resp.status() {
            401 => Err(ReplayError::SessionExpired),
            200 => resp
                .json()
                .map_err(|_| ReplayError::FormatChanged("not-json")),
            _ => Err(ReplayError::Upstream("data-status")),
        }
    }

    /// `augmentedSynthesisViews`: every contract of the user.
    pub async fn synthesis(&self, token: &Token) -> Result<Value, ReplayError> {
        let mut url = self
            .site
            .data_base
            .join("/bapi/contract/v2/augmentedSynthesisViews")
            .map_err(|_| ReplayError::HostNotAllowed)?;
        url.query_pairs_mut().extend_pairs(SYNTHESIS_QUERY);
        self.get_json(&url, token).await
    }

    /// One page of `/pfm/user/v1.1/transactions` for one account.
    pub async fn transactions_page(
        &self,
        token: &Token,
        account_id: &str,
        page_token: Option<&str>,
    ) -> Result<Value, ReplayError> {
        let mut url = self
            .site
            .data_base
            .join("/pfm/user/v1.1/transactions")
            .map_err(|_| ReplayError::HostNotAllowed)?;
        {
            let mut q = url.query_pairs_mut();
            q.append_pair("businessType", "UserProfile");
            q.append_pair("include", "Merchant");
            q.append_pair("take", PAGE_SIZE);
            q.append_pair("includeDisabledAccounts", "true");
            q.append_pair("accountIds", account_id);
            q.append_pair("orderBy", "ByParsedData");
            q.append_pair("parsedDataNameToOrderBy", "accountingDate");
            q.append_pair("includeSummary", "true");
            q.append_pair("useAndSearchForParsedData", "false");
            q.append_pair(
                "parsedData",
                r#"[{"key":"transactionGranularityCode","value":"IN"},{"key":"transactionGranularityCode","value":"ST"},{"key":"status","value":"AC"}]"#,
            );
            if let Some(t) = page_token {
                q.append_pair("pageToken", t);
            }
        }
        self.get_json(&url, token).await
    }
}

/// How long to wait between two attempts of a probe (kept here so tests can shrink it).
pub fn probe_pause(minutes: u64, scale: Duration) -> Duration {
    scale.saturating_mul(u32::try_from(minutes).unwrap_or(u32::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_challenge_matches_rfc7636_example() {
        assert_eq!(
            s256("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn cookie_domains_match_parents_only() {
        assert!(domain_matches(
            ".banquepopulaire.fr",
            "www.banquepopulaire.fr"
        ));
        assert!(domain_matches(
            "www.banquepopulaire.fr",
            "www.banquepopulaire.fr"
        ));
        assert!(!domain_matches(
            ".banquepopulaire.fr",
            "evilbanquepopulaire.fr"
        ));
    }
}
