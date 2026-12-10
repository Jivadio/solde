// SPDX-License-Identifier: AGPL-3.0-or-later
//! The La Banque Postale session is the login's cookie jar, and nothing else:
//! no identifier, no code, no keypad positions.
//!
//! The [`SessionBlob`] is sealed by the sync engine; this module never writes
//! anything to disk.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use solde_connector_sdk::{ConnectorError, SecretString, SessionBlob};

/// What the connector keeps in its [`SessionBlob`]. No `Debug`: it holds
/// cookies, wiped when the session drops.
#[derive(Default)]
pub struct Session {
    /// Cookie name to value. The values are secrets: never logged.
    cookies: BTreeMap<String, SecretString>,
}

#[derive(Deserialize)]
struct WireSession {
    #[serde(default)]
    cookies: BTreeMap<String, String>,
}

/// The same session, borrowed, for serialization: it writes the exposed
/// cookie values straight into the blob, without an intermediate map of
/// copies.
#[derive(Serialize)]
struct WireSessionRef<'a> {
    cookies: BTreeMap<&'a str, &'a str>,
}

impl Session {
    /// An unreadable blob is an expired session, never a crash.
    pub fn read(blob: &SessionBlob) -> Result<Self, ConnectorError> {
        let wire: WireSession =
            serde_json::from_slice(blob.expose()).map_err(|_| ConnectorError::SessionExpired)?;
        Ok(Self {
            cookies: wire
                .cookies
                .into_iter()
                .map(|(name, value)| (name, SecretString::new(value)))
                .collect(),
        })
    }

    pub fn write(&self) -> Result<SessionBlob, ConnectorError> {
        let cookies = self
            .cookies
            .iter()
            .map(|(name, value)| (name.as_str(), value.expose()))
            .collect();
        let wire = WireSessionRef { cookies };
        let bytes = serde_json::to_vec(&wire)
            .map_err(|_| ConnectorError::broken("cannot encode the session"))?;
        Ok(SessionBlob::new(bytes))
    }

    /// A session read from a browser's `cookie` header value (`a=b; c=d`).
    /// Values may contain `=`: only the first one separates the pair.
    pub fn from_header(header: &str) -> Self {
        let cookies = header
            .split(';')
            .filter_map(|pair| {
                let (name, value) = pair.trim().split_once('=')?;
                let name = name.trim();
                if name.is_empty() {
                    return None;
                }
                Some((name.to_owned(), SecretString::new(value.to_owned())))
            })
            .collect();
        Self { cookies }
    }

    pub fn is_empty(&self) -> bool {
        self.cookies.is_empty()
    }

    /// Keeps every `set-cookie` value of a response. An emptied cookie is
    /// removed, as a browser would: keeping it would send a dead value
    /// forever.
    pub fn absorb<'a>(&mut self, set_cookies: impl IntoIterator<Item = &'a str>) {
        for header in set_cookies {
            let Some((name, value, attributes)) = split_cookie(header) else {
                continue;
            };
            let deleted = value.is_empty()
                || attributes.contains("max-age=0")
                || attributes.contains("max-age=-");
            if deleted {
                self.cookies.remove(name);
            } else {
                self.cookies
                    .insert(name.to_owned(), SecretString::new(value.to_owned()));
            }
        }
    }

    /// The `cookie` header value, or `None` without a session.
    pub fn cookie_header(&self) -> Option<String> {
        if self.cookies.is_empty() {
            return None;
        }
        Some(
            self.cookies
                .iter()
                .map(|(name, value)| format!("{name}={}", value.expose()))
                .collect::<Vec<_>>()
                .join("; "),
        )
    }
}

/// Splits `name=value; Path=/; ...` into its three useful parts. The
/// attributes are lower-cased for the deletion test.
fn split_cookie(header: &str) -> Option<(&str, &str, String)> {
    let mut parts = header.split(';');
    let pair = parts.next()?;
    let (name, value) = pair.split_once('=')?;
    let name = name.trim();
    if name.is_empty() {
        return None;
    }
    let attributes = parts
        .map(|attribute| attribute.trim().to_ascii_lowercase())
        .collect::<Vec<_>>()
        .join("; ");
    Some((name, value.trim(), attributes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cookie_is_kept_without_its_attributes() {
        let mut session = Session::default();
        session.absorb(["LBPSESSION=abc; Path=/; Secure; HttpOnly"]);
        assert_eq!(session.cookie_header().as_deref(), Some("LBPSESSION=abc"));
    }

    #[test]
    fn an_emptied_cookie_is_forgotten() {
        let mut session = Session::default();
        session.absorb(["LBPSESSION=abc; Path=/"]);
        session.absorb(["LBPSESSION=; Max-Age=0; Path=/"]);
        assert!(session.is_empty());
    }

    #[test]
    fn a_blob_round_trips_and_never_holds_a_credential() {
        let mut session = Session::default();
        session.absorb(["LBPSESSION=abc; Path=/"]);
        let blob = session.write().expect("write");
        let text = String::from_utf8_lossy(blob.expose()).into_owned();
        assert!(text.contains("\"LBPSESSION\":\"abc\""));
        assert!(!text.contains("code"));
        let reread = Session::read(&blob).expect("read");
        assert_eq!(reread.cookie_header().as_deref(), Some("LBPSESSION=abc"));
    }

    #[test]
    fn an_unreadable_blob_is_an_expired_session() {
        let blob = SessionBlob::new(b"not json".to_vec());
        assert!(matches!(
            Session::read(&blob),
            Err(ConnectorError::SessionExpired)
        ));
    }
}
