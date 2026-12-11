// SPDX-License-Identifier: AGPL-3.0-or-later
//! The La Banque Postale session is the login's cookie jar, and nothing else:
//! no identifier, no code, no keypad positions.
//!
//! The jar keeps each cookie with its domain and path, as a browser does: the
//! bank sets cookies on several paths of the same host, and two cookies of the
//! same name may coexist on distinct paths. Which ones a request sends is
//! decided per request, by the URL the request targets.
//!
//! The [`SessionBlob`] is sealed by the sync engine; this module never writes
//! anything to disk.

use serde::{Deserialize, Serialize};
use solde_connector_sdk::http::Url;
use solde_connector_sdk::{ConnectorError, SecretString, SessionBlob};

/// What the connector keeps in its [`SessionBlob`]. No `Debug`: it holds
/// cookies, wiped when the session drops.
#[derive(Default)]
pub struct Session {
    /// The cookies, each with the scope the bank gave it. The values are
    /// secrets: never logged.
    cookies: Vec<StoredCookie>,
    /// The helper's handle on the browser session this login kept open, so the
    /// data reads can render the bank's pages. An opaque capability, sealed
    /// with the blob; `None` for a session taken over HTTP only.
    browser: Option<String>,
}

/// One cookie and the scope it belongs to. The value is a secret.
struct StoredCookie {
    name: String,
    value: SecretString,
    /// The cookie's domain, as the browser reported it: a leading dot marks a
    /// cookie the whole parent domain may receive; without one, only that
    /// exact host may.
    domain: String,
    /// The cookie's path; `/` when none was given.
    path: String,
}

#[derive(Deserialize)]
struct WireSession {
    #[serde(default)]
    browser: Option<String>,
    #[serde(default)]
    cookies: Vec<WireCookie>,
}

#[derive(Deserialize)]
struct WireCookie {
    name: String,
    #[serde(default)]
    value: String,
    #[serde(default)]
    domain: String,
    #[serde(default)]
    path: String,
}

#[derive(Serialize)]
struct WireSessionRef<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    browser: Option<&'a str>,
    cookies: Vec<WireCookieRef<'a>>,
}

#[derive(Serialize)]
struct WireCookieRef<'a> {
    name: &'a str,
    value: &'a str,
    domain: &'a str,
    path: &'a str,
}

impl Session {
    /// An unreadable blob is an expired session, never a crash. Blobs of the
    /// previous, name-only format land here too: the session they describe is
    /// not usable without its scopes, so it is expired, not guessed at.
    pub fn read(blob: &SessionBlob) -> Result<Self, ConnectorError> {
        let wire: WireSession =
            serde_json::from_slice(blob.expose()).map_err(|_| ConnectorError::SessionExpired)?;
        let cookies = wire
            .cookies
            .into_iter()
            .filter(|cookie| !cookie.name.is_empty())
            .map(|cookie| StoredCookie {
                name: cookie.name,
                value: SecretString::new(cookie.value),
                domain: cookie.domain,
                path: normalise_path(&cookie.path),
            })
            .collect();
        Ok(Self {
            cookies,
            browser: wire.browser.filter(|handle| !handle.is_empty()),
        })
    }

    pub fn write(&self) -> Result<SessionBlob, ConnectorError> {
        let wire = WireSessionRef {
            browser: self.browser.as_deref(),
            cookies: self
                .cookies
                .iter()
                .map(|cookie| WireCookieRef {
                    name: cookie.name.as_str(),
                    value: cookie.value.expose(),
                    domain: cookie.domain.as_str(),
                    path: cookie.path.as_str(),
                })
                .collect(),
        };
        let bytes = serde_json::to_vec(&wire)
            .map_err(|_| ConnectorError::broken("cannot encode the session"))?;
        Ok(SessionBlob::new(bytes))
    }

    /// The cookies of a browser state, scopes included.
    pub fn from_browser(cookies: &[solde_connector_sdk::browser::Cookie]) -> Self {
        Self {
            cookies: cookies
                .iter()
                .filter(|cookie| !cookie.name.is_empty())
                .map(|cookie| StoredCookie {
                    name: cookie.name.clone(),
                    value: SecretString::new(cookie.value.expose().to_owned()),
                    domain: cookie.domain.to_ascii_lowercase(),
                    path: normalise_path(&cookie.path),
                })
                .collect(),
            browser: None,
        }
    }

    /// The helper handle of the browser session this login kept open.
    pub fn with_browser(mut self, handle: &str) -> Self {
        self.browser = Some(handle.to_owned());
        self
    }

    /// The helper handle, when the session drives the browser.
    pub fn browser(&self) -> Option<&str> {
        self.browser.as_deref()
    }

    pub fn is_empty(&self) -> bool {
        self.cookies.is_empty() && self.browser.is_none()
    }

    /// Keeps every `set-cookie` value of a response to `url`. An emptied or
    /// expired cookie is removed, as a browser would.
    pub fn absorb<'a>(&mut self, set_cookies: impl IntoIterator<Item = &'a str>, url: &Url) {
        let host = url.host_str().unwrap_or_default().to_ascii_lowercase();
        let default_path = directory_path(url.path());
        for header in set_cookies {
            let Some(parsed) = parse_set_cookie(header, &host, &default_path) else {
                continue;
            };
            let scope = |cookie: &StoredCookie| {
                cookie.name == parsed.name
                    && cookie.domain == parsed.domain
                    && cookie.path == parsed.path
            };
            if parsed.deleted {
                self.cookies.retain(|cookie| !scope(cookie));
            } else {
                match self.cookies.iter_mut().find(|cookie| scope(cookie)) {
                    Some(existing) => existing.value = SecretString::new(parsed.value),
                    None => self.cookies.push(StoredCookie {
                        name: parsed.name,
                        value: SecretString::new(parsed.value),
                        domain: parsed.domain,
                        path: parsed.path,
                    }),
                }
            }
        }
    }

    /// The `cookie` header value for `url`, or `None` when none applies.
    ///
    /// A domain cookie (leading dot) matches the host and its subdomains; a
    /// cookie without one matches that exact host only. A path matches when it
    /// is a prefix of the request path on a segment boundary.
    pub fn cookie_header(&self, url: &Url) -> Option<String> {
        let host = url.host_str().unwrap_or_default().to_ascii_lowercase();
        let request_path = normalise_path(url.path());
        let mut matching: Vec<&StoredCookie> = self
            .cookies
            .iter()
            .filter(|cookie| domain_matches(&host, &cookie.domain))
            .filter(|cookie| path_matches(&request_path, &cookie.path))
            .collect();
        if matching.is_empty() {
            return None;
        }
        // RFC 6265 § 5.4: longer paths first; the order inside one path is not
        // significant to the bank.
        matching.sort_by(|a, b| {
            b.path
                .len()
                .cmp(&a.path.len())
                .then_with(|| a.name.cmp(&b.name))
        });
        Some(
            matching
                .into_iter()
                .map(|cookie| format!("{}={}", cookie.name, cookie.value.expose()))
                .collect::<Vec<_>>()
                .join("; "),
        )
    }
}

/// `/` for an empty path, and the path exactly as the bank wrote it otherwise.
fn normalise_path(path: &str) -> String {
    if path.is_empty() {
        "/".to_owned()
    } else {
        path.to_owned()
    }
}

/// The default cookie path of a request: its directory (RFC 6265 §5.1.4).
fn directory_path(path: &str) -> String {
    match path.rfind('/') {
        Some(0) | None => "/".to_owned(),
        Some(index) => path[..index].to_owned(),
    }
}

fn domain_matches(host: &str, domain: &str) -> bool {
    match domain.strip_prefix('.') {
        Some(parent) => {
            let parent = parent.trim_end_matches('.');
            !parent.is_empty() && (host == parent || host.ends_with(&format!(".{parent}")))
        }
        None => !domain.is_empty() && host == domain,
    }
}

fn path_matches(request_path: &str, cookie_path: &str) -> bool {
    if cookie_path == "/" || request_path == cookie_path {
        return true;
    }
    if !request_path.starts_with(cookie_path) {
        return false;
    }
    cookie_path.ends_with('/') || request_path.as_bytes().get(cookie_path.len()) == Some(&b'/')
}

/// What one `set-cookie` header says, with the scope it applies to.
struct ParsedCookie {
    name: String,
    value: String,
    domain: String,
    path: String,
    deleted: bool,
}

fn parse_set_cookie(header: &str, host: &str, default_path: &str) -> Option<ParsedCookie> {
    let mut parts = header.split(';');
    let pair = parts.next()?;
    let (name, value) = pair.split_once('=')?;
    let name = name.trim();
    if name.is_empty() {
        return None;
    }
    let value = value.trim();
    let mut domain = None;
    let mut path = None;
    let mut deleted = value.is_empty();
    for attribute in parts {
        let attribute = attribute.trim();
        let (key, value) = match attribute.split_once('=') {
            Some((key, value)) => (key.trim(), value.trim()),
            None => (attribute, ""),
        };
        match key.to_ascii_lowercase().as_str() {
            "domain" => {
                if !value.is_empty() {
                    // RFC 6265 §5.2.3: a `Domain` attribute always makes a
                    // domain cookie, with or without the leading dot the
                    // browser writes. Stored host-only, it would never reach
                    // the bank's own subdomain, and would not replace the
                    // browser's dotted copy either.
                    let value = value.to_ascii_lowercase();
                    domain = Some(if value.starts_with('.') {
                        value
                    } else {
                        format!(".{value}")
                    });
                }
            }
            "path" => {
                if value.starts_with('/') {
                    path = Some(value.to_owned());
                }
            }
            "max-age" => {
                if value == "0" || value == "-1" {
                    deleted = true;
                }
            }
            // The deletion stamp every browser writes for an expired cookie.
            "expires" if value.starts_with("Thu, 01 Jan 1970") => deleted = true,
            _ => {}
        }
    }
    Some(ParsedCookie {
        name: name.to_owned(),
        value: value.to_owned(),
        // A `Domain` attribute keeps the dot the bank wrote; without it the
        // cookie is host-only, and the bare host is the scope.
        domain: domain.unwrap_or_else(|| host.to_owned()),
        path: path.unwrap_or_else(|| default_path.to_owned()),
        deleted,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(raw: &str) -> Url {
        Url::parse(raw).expect("a test URL")
    }

    fn cookie(name: &str, value: &str, domain: &str, path: &str) -> StoredCookie {
        StoredCookie {
            name: name.to_owned(),
            value: SecretString::new(value.to_owned()),
            domain: domain.to_owned(),
            path: path.to_owned(),
        }
    }

    fn host(domain: &str) -> solde_connector_sdk::browser::Cookie {
        solde_connector_sdk::browser::Cookie {
            name: "S".to_owned(),
            value: SecretString::new("value".to_owned()),
            domain: domain.to_owned(),
            path: "/".to_owned(),
            expires: None,
            http_only: true,
            secure: true,
        }
    }

    #[test]
    fn a_session_round_trips_with_its_scopes() {
        let session = Session {
            browser: Some("helper-handle".to_owned()),
            cookies: vec![
                cookie("S", "one", "voscomptesenligne.labanquepostale.fr", "/"),
                cookie("S", "two", ".labanquepostale.fr", "/auth"),
            ],
        };
        let blob = session.write().expect("encodes");
        let read = Session::read(&blob).expect("reads");
        assert_eq!(read.cookies.len(), 2);
        assert_eq!(
            read.browser(),
            Some("helper-handle"),
            "the browser handle the data reads need travels with the blob"
        );
        assert_eq!(
            read.cookies[0].domain,
            "voscomptesenligne.labanquepostale.fr"
        );
        assert_eq!(read.cookies[1].path, "/auth");
        assert_eq!(
            read.cookie_header(&url("https://voscomptesenligne.labanquepostale.fr/auth/x"))
                .as_deref(),
            Some("S=two; S=one"),
            "the deeper path goes first, same name or not"
        );
    }

    #[test]
    fn a_host_only_cookie_does_not_follow_subdomains() {
        let session = Session {
            browser: None,
            cookies: vec![
                cookie("A", "1", "voscomptesenligne.labanquepostale.fr", "/"),
                cookie("B", "2", ".labanquepostale.fr", "/"),
            ],
        };
        assert_eq!(
            session
                .cookie_header(&url(
                    "https://voscomptesenligne.labanquepostale.fr/voscomptes"
                ))
                .as_deref(),
            Some("A=1; B=2")
        );
        assert_eq!(
            session
                .cookie_header(&url("https://autre.labanquepostale.fr/x"))
                .as_deref(),
            Some("B=2"),
            "the host-only cookie stays on its host"
        );
    }

    #[test]
    fn a_path_is_matched_on_a_segment_boundary() {
        let session = Session {
            browser: None,
            cookies: vec![cookie(
                "S",
                "v",
                "voscomptesenligne.labanquepostale.fr",
                "/auth",
            )],
        };
        let base = "https://voscomptesenligne.labanquepostale.fr";
        assert!(
            session
                .cookie_header(&url(&format!("{base}/auth/x")))
                .is_some()
        );
        assert!(
            session
                .cookie_header(&url(&format!("{base}/auth")))
                .is_some()
        );
        assert!(
            session
                .cookie_header(&url(&format!("{base}/authentic/x")))
                .is_none(),
            "a prefix that is not a path segment does not match"
        );
    }

    #[test]
    fn a_set_cookie_keeps_its_scope_and_an_emptied_one_is_removed() {
        let mut session = Session::default();
        let page = url("https://voscomptesenligne.labanquepostale.fr/voscomptes/x");
        session.absorb(
            ["S=one; Path=/voscomptes; Domain=.labanquepostale.fr; Secure"],
            &page,
        );
        session.absorb(["T=two"], &page);
        assert_eq!(session.cookies.len(), 2);
        assert_eq!(
            session.cookie_header(&page).as_deref(),
            Some("S=one; T=two")
        );
        session.absorb(["T=; Max-Age=0"], &page);
        assert_eq!(session.cookie_header(&page).as_deref(), Some("S=one"));
    }

    #[test]
    fn a_domain_attribute_without_a_dot_is_still_a_domain_cookie() {
        let mut session = Session::default();
        let page = url("https://voscomptesenligne.labanquepostale.fr/voscomptes/x");
        session.absorb(["S=one; Domain=labanquepostale.fr; Path=/"], &page);
        // Replaced, not duplicated, by the browser's dotted copy, and sent to
        // the bank's own subdomain rather than to nothing.
        session.absorb(["S=two; Domain=.labanquepostale.fr; Path=/"], &page);
        assert_eq!(session.cookies.len(), 1);
        assert_eq!(
            session
                .cookie_header(&url(
                    "https://voscomptesenligne.labanquepostale.fr/voscomptes"
                ))
                .as_deref(),
            Some("S=two")
        );
    }

    #[test]
    fn an_old_name_only_session_is_expired_not_guessed() {
        let blob = SessionBlob::new(br#"{"cookies":{"S":"value"}}"#.to_vec());
        assert!(Session::read(&blob).is_err());
    }

    #[test]
    fn a_browser_state_carries_its_cookies_with_scopes() {
        let session = Session::from_browser(&[host("voscomptesenligne.labanquepostale.fr")]);
        assert_eq!(
            session
                .cookie_header(&url("https://voscomptesenligne.labanquepostale.fr/"))
                .as_deref(),
            Some("S=value")
        );
        assert!(!session.is_empty());
    }
}
