// SPDX-License-Identifier: AGPL-3.0-or-later
//! The Trade Republic web session is a bundle of cookies. This keeps them, and
//! only them: no phone number, no PIN, no OTP.
//!
//! The file is written under the (gitignored) state directory. It is as
//! sensitive as a password: the probe never prints a cookie value and the
//! report only says how many there are and how old they are.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use solde_connector_sdk::http::HttpResponse;

use crate::error::{Error, Result};

const SESSION_FILE: &str = "session.json";

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Session {
    /// RFC 3339 timestamp of the login that produced these cookies.
    #[serde(default)]
    pub logged_in_at: Option<String>,
    /// Cookie name to value. Never printed.
    #[serde(default)]
    pub cookies: BTreeMap<String, String>,
}

impl Session {
    pub fn path(state_dir: &Path) -> PathBuf {
        state_dir.join(SESSION_FILE)
    }

    /// `None` when no session was saved yet.
    pub fn load(state_dir: &Path) -> Result<Option<Self>> {
        let path = Self::path(state_dir);
        match std::fs::read_to_string(&path) {
            Ok(text) => Ok(Some(serde_json::from_str(&text)?)),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err.into()),
        }
    }

    pub fn save(&self, state_dir: &Path) -> Result<()> {
        create_private_dir(state_dir)?;
        let text = serde_json::to_string_pretty(self)?;
        write_private(&Self::path(state_dir), &text)?;
        Ok(())
    }

    /// Keeps every `set-cookie` of a response. Values are truncated at the
    /// first `;` (attributes are not part of the cookie).
    pub fn absorb(&mut self, response: &HttpResponse) {
        for header in response.header_all("set-cookie") {
            if let Some((name, value)) = split_cookie(header) {
                self.cookies.insert(name.to_owned(), value.to_owned());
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
                .map(|(name, value)| format!("{name}={value}"))
                .collect::<Vec<_>>()
                .join("; "),
        )
    }

    /// One cookie value. Never print it.
    pub fn cookie(&self, name: &str) -> Option<&str> {
        self.cookies.get(name).map(String::as_str)
    }

    /// Cookie names only: schema, not data, so they can go in the report.
    pub fn cookie_names(&self) -> Vec<&str> {
        self.cookies.keys().map(String::as_str).collect()
    }

    /// The account the session acts for, needed by the refresh call and never
    /// printed: the `tr_subject` cookie when the deployment sets it, else the
    /// `sub` claim of the `tr_claims` JWT.
    pub fn subject(&self) -> Option<String> {
        use base64::Engine as _;
        if let Some(subject) = self.cookie("tr_subject").filter(|value| !value.is_empty()) {
            return Some(subject.to_owned());
        }
        let claims = self.cookie("tr_claims")?;
        let payload = claims.split('.').nth(1).unwrap_or(claims);
        let decoded = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(payload)
            .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(payload))
            .ok()?;
        let value: serde_json::Value = serde_json::from_slice(&decoded).ok()?;
        value
            .get("sub")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
    }

    pub fn cookie_count(&self) -> usize {
        self.cookies.len()
    }

    /// How long ago the login happened, in whole hours.
    pub fn age_hours(&self) -> Option<i64> {
        let logged_in_at = self.logged_in_at.as_deref()?;
        let then = chrono::DateTime::parse_from_rfc3339(logged_in_at).ok()?;
        let elapsed = chrono::Utc::now().signed_duration_since(then);
        Some(elapsed.num_hours())
    }

    pub fn mark_logged_in(&mut self) {
        self.logged_in_at = Some(chrono::Utc::now().to_rfc3339());
    }
}

fn split_cookie(header: &str) -> Option<(&str, &str)> {
    let pair = header.split(';').next()?;
    let (name, value) = pair.split_once('=')?;
    let name = name.trim();
    if name.is_empty() {
        return None;
    }
    Some((name, value.trim()))
}

/// Writes a file only its owner can read on Unix: it holds a refresh token, and
/// the state directory may sit in a shared checkout. The file is *created* with
/// `0600` (not written and then tightened), and a pre-existing one is fixed too.
/// On Windows there is no equivalent: the file inherits the profile's ACLs.
fn write_private(path: &Path, contents: &str) -> std::io::Result<()> {
    use std::io::Write as _;

    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(contents.as_bytes())?;
    file.sync_all()
}

/// Creates the state directory (and any missing parent) so only its owner can
/// enter it on Unix, and tightens a pre-existing one: the files inside are
/// `0600`, the directory listing should not be open either. On Windows the
/// directory inherits the profile's ACLs.
fn create_private_dir(path: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    builder.create(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Reads a state file that must exist (the probes need a login first).
pub fn load_required(state_dir: &Path) -> Result<Session> {
    Session::load(state_dir)?.ok_or_else(|| {
        Error::Usage(format!(
            "no saved session in {}: run `tr-spike login` first",
            state_dir.display()
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh, unique scratch directory under the system temp dir.
    #[cfg(unix)]
    fn scratch_dir(name: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        std::env::temp_dir().join(format!("tr-spike-{name}-{}-{nanos}", std::process::id()))
    }

    #[cfg(unix)]
    fn mode_of(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::metadata(path)
            .expect("read the metadata")
            .permissions()
            .mode()
            & 0o777
    }

    #[cfg(unix)]
    #[test]
    fn saving_keeps_the_state_dir_and_the_session_file_owner_only() {
        let root = scratch_dir("session-mode");
        let dir = root.join("nested").join(".state");
        Session::default().save(&dir).expect("save the session");
        let modes = (mode_of(&root), mode_of(&dir), mode_of(&Session::path(&dir)));
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(modes, (0o700, 0o700, 0o600));
    }

    #[cfg(unix)]
    #[test]
    fn saving_tightens_an_existing_open_state_dir() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = scratch_dir("open-dir");
        std::fs::create_dir_all(&dir).expect("create the directory");
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755))
            .expect("open the directory");
        Session::default().save(&dir).expect("save the session");
        let modes = (mode_of(&dir), mode_of(&Session::path(&dir)));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(modes, (0o700, 0o600));
    }

    #[test]
    fn a_cookie_header_is_split_at_the_attributes() {
        assert_eq!(
            split_cookie("tr_session=abc; Path=/api; Secure"),
            Some(("tr_session", "abc"))
        );
        assert_eq!(split_cookie("novalue"), None);
    }
}
