// SPDX-License-Identifier: AGPL-3.0-or-later
//! What the connector keeps in its [`SessionBlob`]: the IAG cookie jar, the
//! device id the bank trusts after a Sécur'Pass (`termId`), the regional
//! code, when the session was opened and last used, and the short-lived
//! access token.
//!
//! Never the identifier, the password, a keypad key id or a keypad mapping:
//! an unattended sync reads this blob. The engine seals it as a whole; it is
//! still as sensitive as a password while the bank session lives (4 hours at
//! most), since its cookies open the account.

use serde::{Deserialize, Serialize};
use solde_connector_sdk::http::{HttpResponse, Url};
use solde_connector_sdk::{ConnectorError, DateTime, SessionBlob};

/// The bank ends its session 10 minutes after the last request (S2 § 2.3).
pub const IDLE_SECONDS: i64 = 10 * 60;
/// ... and 4 hours after the login, whatever happens.
pub const MAX_SECONDS: i64 = 4 * 60 * 60;
/// Treat a session as dead a little before the bank does.
const MARGIN_SECONDS: i64 = 60;
/// Renew the access token this long before it expires.
const TOKEN_MARGIN_SECONDS: i64 = 30;
/// The access token's lifetime when the bank does not say (S2 § 2.3: 269 s).
pub const DEFAULT_TOKEN_SECONDS: i64 = 269;

const VERSION: u32 = 1;

/// One cookie, with what decides where it is sent.
#[derive(Serialize, Deserialize)]
struct Cookie {
    name: String,
    value: String,
    /// Lower-case domain, without a leading dot.
    domain: String,
    /// No `Domain` attribute: sent to that exact host only.
    host_only: bool,
    path: String,
    /// Unix seconds; `None` for a session cookie.
    expires: Option<i64>,
}

/// A minimal cookie jar (RFC 6265: domain, path and expiry matching). The
/// SDK's `HttpClient` keeps no cookies by design; the IAG session lives in
/// one. Only cookies set by an allow-listed bank host ever get in, and they
/// are only sent back to the hosts they match.
#[derive(Serialize, Deserialize, Default)]
pub struct Jar {
    cookies: Vec<Cookie>,
}

impl Jar {
    /// Keeps every `set-cookie` of an answer from `url`.
    pub fn absorb(&mut self, url: &Url, response: &HttpResponse, now: i64) {
        self.absorb_headers(url, response.header_all("set-cookie"), now);
    }

    fn absorb_headers<'h>(&mut self, url: &Url, headers: impl Iterator<Item = &'h str>, now: i64) {
        for header in headers {
            if let Some(cookie) = parse_set_cookie(url, header, now) {
                self.cookies.retain(|held| {
                    !(held.name == cookie.name
                        && held.domain == cookie.domain
                        && held.path == cookie.path)
                });
                if cookie.expires.is_none_or(|expires| expires > now) {
                    self.cookies.push(cookie);
                }
            }
        }
    }

    /// The `cookie` header for a request to `url`, or `None`.
    pub fn header(&self, url: &Url, now: i64) -> Option<String> {
        let host = url.host_str()?.to_ascii_lowercase();
        let path = url.path();
        let pairs: Vec<String> = self
            .cookies
            .iter()
            .filter(|cookie| cookie.expires.is_none_or(|expires| expires > now))
            .filter(|cookie| domain_matches(cookie, &host))
            .filter(|cookie| path_matches(&cookie.path, path))
            .map(|cookie| format!("{}={}", cookie.name, cookie.value))
            .collect();
        (!pairs.is_empty()).then(|| pairs.join("; "))
    }

    pub fn is_empty(&self) -> bool {
        self.cookies.is_empty()
    }
}

fn domain_matches(cookie: &Cookie, host: &str) -> bool {
    if cookie.host_only {
        return host == cookie.domain;
    }
    host == cookie.domain || host.ends_with(&format!(".{}", cookie.domain))
}

fn path_matches(cookie_path: &str, request_path: &str) -> bool {
    if cookie_path == "/" || cookie_path == request_path {
        return true;
    }
    request_path.starts_with(cookie_path)
        && (cookie_path.ends_with('/')
            || request_path.as_bytes().get(cookie_path.len()) == Some(&b'/'))
}

fn parse_set_cookie(url: &Url, header: &str, now: i64) -> Option<Cookie> {
    let mut parts = header.split(';');
    let (name, value) = parts.next()?.split_once('=')?;
    let name = name.trim();
    if name.is_empty() {
        return None;
    }
    let host = url.host_str()?.to_ascii_lowercase();
    let mut cookie = Cookie {
        name: name.to_owned(),
        value: value.trim().to_owned(),
        domain: host.clone(),
        host_only: true,
        path: default_path(url.path()),
        expires: None,
    };
    let mut max_age = None;
    for attribute in parts {
        let (key, val) = attribute
            .split_once('=')
            .map_or((attribute.trim(), ""), |(k, v)| (k.trim(), v.trim()));
        match key.to_ascii_lowercase().as_str() {
            "domain" if !val.is_empty() => {
                let domain = val.trim_start_matches('.').to_ascii_lowercase();
                // A host may only set a cookie for itself or a parent domain,
                // and never for a public suffix.
                if !domain.contains('.')
                    || (host != domain && !host.ends_with(&format!(".{domain}")))
                {
                    return None;
                }
                cookie.domain = domain;
                cookie.host_only = false;
            }
            "path" if val.starts_with('/') => cookie.path = val.to_owned(),
            "max-age" => max_age = val.parse::<i64>().ok(),
            "expires" => {
                cookie.expires = DateTime::parse_from_rfc2822(val)
                    .ok()
                    .map(|when| when.timestamp());
            }
            _ => {}
        }
    }
    if let Some(seconds) = max_age {
        cookie.expires = Some(now.saturating_add(seconds));
    }
    Some(cookie)
}

fn default_path(request_path: &str) -> String {
    match request_path.rfind('/') {
        Some(0) | None => "/".to_owned(),
        Some(index) => request_path[..index].to_owned(),
    }
}

/// An access token and when it stops working (Unix seconds).
#[derive(Serialize, Deserialize)]
pub struct Token {
    pub value: String,
    pub expires_at: i64,
}

impl Token {
    /// `expires_in` seconds from `now`, renewed a little early.
    pub fn new(value: String, expires_in: Option<i64>, now: i64) -> Self {
        let lifetime = expires_in.unwrap_or(DEFAULT_TOKEN_SECONDS);
        Self {
            value,
            expires_at: now.saturating_add(lifetime - TOKEN_MARGIN_SECONDS),
        }
    }

    pub fn usable(&self, now: i64) -> bool {
        now < self.expires_at
    }
}

/// The saved session.
#[derive(Serialize, Deserialize)]
pub struct Session {
    v: u32,
    /// Random, per login: tells the connector's in-memory state which login
    /// it belongs to.
    pub key: String,
    /// The regional bank code (public: it is part of the bank's host names).
    pub region: String,
    /// The device id the bank trusts after an approved Sécur'Pass, sent as
    /// `X-Id-Terminal`. Not a credential: it opens nothing on its own.
    pub term_id: String,
    /// Unix seconds of the login that opened the bank session.
    pub logged_in_at: i64,
    /// Unix seconds of the last request this blob knows of.
    pub last_activity: i64,
    pub jar: Jar,
    #[serde(default)]
    pub token: Option<Token>,
}

impl Session {
    pub fn new(key: String, region: String, term_id: String, jar: Jar, now: i64) -> Self {
        Self {
            v: VERSION,
            key,
            region,
            term_id,
            logged_in_at: now,
            last_activity: now,
            jar,
            token: None,
        }
    }

    /// Reads a saved session; `None` when it is not one of ours.
    pub fn read(blob: &SessionBlob) -> Option<Self> {
        serde_json::from_slice::<Self>(blob.expose())
            .ok()
            .filter(|session| session.v == VERSION)
    }

    pub fn write(&self) -> Result<SessionBlob, ConnectorError> {
        serde_json::to_vec(self)
            .map(SessionBlob::new)
            .map_err(|_| ConnectorError::broken("cannot encode the session"))
    }

    /// Whether the bank session may still be alive at `now`, from the
    /// stored times alone (no request): neither idle for 10 minutes nor
    /// older than 4 hours, with a margin.
    pub fn alive(&self, now: i64) -> bool {
        !self.jar.is_empty()
            && now < self.last_activity + IDLE_SECONDS - MARGIN_SECONDS
            && now < self.logged_in_at + MAX_SECONDS - MARGIN_SECONDS
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(text: &str) -> Url {
        Url::parse(text).expect("url")
    }

    #[test]
    fn cookies_go_back_to_the_hosts_and_paths_they_match() {
        let mut jar = Jar::default();
        let from = url("https://12345-auth-iag.banquepopulaire.fr/am/json/authenticate");
        jar.absorb_headers(
            &from,
            [
                "iam=one; Path=/; Secure; HttpOnly",
                "wide=two; Domain=.banquepopulaire.fr; Path=/",
                "am=three; Path=/am",
                "gone=four; Max-Age=0",
                "evil=five; Domain=example.org",
                "tld=six; Domain=fr",
            ]
            .into_iter(),
            1_000,
        );
        assert_eq!(
            jar.header(
                &url("https://12345-auth-iag.banquepopulaire.fr/am/x"),
                1_000
            )
            .as_deref(),
            Some("iam=one; wide=two; am=three")
        );
        assert_eq!(
            jar.header(&url("https://rs-ext.banquepopulaire.fr/bapi"), 1_000)
                .as_deref(),
            Some("wide=two")
        );
        assert_eq!(
            jar.header(&url("https://12345-auth-iag.banquepopulaire.fr/amx"), 1_000)
                .as_deref(),
            Some("iam=one; wide=two")
        );
        assert_eq!(jar.header(&url("https://example.org/"), 1_000), None);
    }

    #[test]
    fn a_session_dies_idle_or_old() {
        let mut jar = Jar::default();
        jar.absorb_headers(
            &url("https://12345-auth-iag.banquepopulaire.fr/"),
            ["iam=one; Path=/"].into_iter(),
            0,
        );
        let mut session = Session::new("k".into(), "12345".into(), "t".into(), jar, 0);
        assert!(session.alive(60));
        assert!(!session.alive(IDLE_SECONDS));
        session.last_activity = MAX_SECONDS - 120;
        assert!(!session.alive(MAX_SECONDS));
        session.jar = Jar::default();
        assert!(!session.alive(0), "no cookie, no session");

        let token = Token::new("t".into(), Some(269), 0);
        assert!(token.usable(200) && !token.usable(240));
    }
}
