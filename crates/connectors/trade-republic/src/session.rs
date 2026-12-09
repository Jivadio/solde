// SPDX-License-Identifier: AGPL-3.0-or-later
//! The Trade Republic web session is a bundle of cookies and the random device
//! id the login announced. This keeps them, and only them: no phone number, no
//! PIN, no code, no OTP.
//!
//! The [`SessionBlob`] is sealed by the sync engine; this module never writes
//! anything to disk.

use std::collections::BTreeMap;

use base64::Engine as _;
use base64::engine::general_purpose::{URL_SAFE, URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use solde_connector_sdk::{ConnectorError, SecretString, SessionBlob};

/// What the connector keeps in its [`SessionBlob`]. No `Debug`: it holds
/// cookies, wiped when the session drops.
#[derive(Default)]
pub struct Session {
    /// Cookie name to value. The values are secrets: never logged.
    cookies: BTreeMap<String, SecretString>,
    /// The device id this login announced, kept so a refresh sends the same
    /// one. Not a credential: a random identifier, never linked to the login.
    device_id: Option<String>,
}

#[derive(Deserialize)]
struct WireSession {
    #[serde(default)]
    cookies: BTreeMap<String, String>,
    #[serde(default)]
    device_id: Option<String>,
}

/// The same session, borrowed, for serialization: it writes the exposed
/// cookie values straight into the blob, without an intermediate map of
/// copies.
#[derive(Serialize)]
struct WireSessionRef<'a> {
    cookies: BTreeMap<&'a str, &'a str>,
    device_id: &'a Option<String>,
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
            device_id: wire.device_id,
        })
    }

    pub fn write(&self) -> Result<SessionBlob, ConnectorError> {
        let cookies = self
            .cookies
            .iter()
            .map(|(name, value)| (name.as_str(), value.expose()))
            .collect();
        let wire = WireSessionRef {
            cookies,
            device_id: &self.device_id,
        };
        let bytes = serde_json::to_vec(&wire)
            .map_err(|_| ConnectorError::broken("cannot encode the session"))?;
        Ok(SessionBlob::new(bytes))
    }

    /// The device id this session announced, if any. An older session has
    /// none and keeps sending no device header.
    pub fn device_id(&self) -> Option<&str> {
        self.device_id.as_deref()
    }

    /// Remembers the device id for later refreshes.
    pub fn remember_device(&mut self, device_id: &str) {
        self.device_id = Some(device_id.to_owned());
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

    pub(crate) fn cookie(&self, name: &str) -> Option<&str> {
        self.cookies.get(name).map(SecretString::expose)
    }

    /// The account the session acts for, needed by the refresh call. Read from
    /// the `tr_subject` cookie when the deployment sets it, else from the
    /// `sub` claim of `tr_claims`. Never printed.
    pub fn subject(&self) -> Option<String> {
        if let Some(subject) = self.cookie("tr_subject").filter(|value| !value.is_empty()) {
            return Some(subject.to_owned());
        }
        let claims = self.cookie("tr_claims")?;
        let payload = claims.split('.').nth(1).unwrap_or(claims);
        let decoded = URL_SAFE_NO_PAD
            .decode(payload)
            .or_else(|_| URL_SAFE.decode(payload))
            .ok()?;
        let value: serde_json::Value = serde_json::from_slice(&decoded).ok()?;
        value
            .get("sub")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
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
        session.absorb(["tr_session=abc; Path=/api; Secure"]);
        assert_eq!(session.cookie_header().as_deref(), Some("tr_session=abc"));
    }

    #[test]
    fn an_emptied_cookie_is_forgotten() {
        let mut session = Session::default();
        session.absorb(["tr_session=abc; Path=/api"]);
        session.absorb(["tr_session=; Max-Age=0; Path=/api"]);
        assert!(session.is_empty());
    }

    #[test]
    fn the_subject_comes_from_the_cookie_or_the_claims() {
        let mut session = Session::default();
        session
            .cookies
            .insert("tr_subject".to_owned(), SecretString::new("subject-1"));
        assert_eq!(session.subject().as_deref(), Some("subject-1"));

        let claims = format!(
            "header.{}.signature",
            URL_SAFE_NO_PAD.encode(r#"{"sub":"s2"}"#)
        );
        let mut session = Session::default();
        session
            .cookies
            .insert("tr_claims".to_owned(), SecretString::new(claims));
        assert_eq!(session.subject().as_deref(), Some("s2"));
    }

    #[test]
    fn the_device_id_survives_a_round_trip() {
        let mut session = Session::default();
        session.remember_device("device-1");
        let blob = session.write().expect("write");
        let reread = Session::read(&blob).expect("read");
        assert_eq!(reread.device_id(), Some("device-1"));
    }

    #[test]
    fn an_older_blob_without_a_device_id_still_reads() {
        let blob = SessionBlob::new(br#"{"cookies":{"tr_session":"abc"}}"#.to_vec());
        let session = Session::read(&blob).expect("read");
        assert_eq!(session.device_id(), None);
        assert_eq!(session.cookie_header().as_deref(), Some("tr_session=abc"));
    }

    #[test]
    fn a_blob_round_trips_and_never_holds_a_credential() {
        let mut session = Session::default();
        session
            .cookies
            .insert("tr_session".to_owned(), SecretString::new("abc"));
        let blob = session.write().expect("write");
        let text = String::from_utf8_lossy(blob.expose()).into_owned();
        assert!(text.contains("\"tr_session\":\"abc\""));
        assert!(!text.contains("pin"));
        let reread = Session::read(&blob).expect("read");
        assert_eq!(reread.cookie_header().as_deref(), Some("tr_session=abc"));
    }
}
