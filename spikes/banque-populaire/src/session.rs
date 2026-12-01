// SPDX-License-Identifier: AGPL-3.0-or-later
//! The saved state: a cookie jar, the device id (`termId`) and the login time.
//! No identifier, no password, no keypad position, no access token.
//!
//! The file is written under the (gitignored) state directory, `0600` on Unix.
//! It is as sensitive as a password: the IAG session cookie opens the account
//! for up to 4 hours. The probe never prints a cookie value.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use solde_connector_sdk::http::{HttpResponse, Url};

use crate::error::{Error, Result};

const SESSION_FILE: &str = "session.json";

/// One cookie, with the attributes that decide where it is sent.
#[derive(Clone, Serialize, Deserialize)]
pub struct Cookie {
    pub name: String,
    pub value: String,
    /// Lower-case domain, without a leading dot.
    pub domain: String,
    /// `true` without a `Domain` attribute: sent to that exact host only.
    pub host_only: bool,
    pub path: String,
    /// Unix seconds; `None` for a session cookie.
    pub expires: Option<i64>,
}

#[derive(Default, Serialize, Deserialize)]
pub struct Session {
    /// RFC 3339 time of the login that produced this state.
    #[serde(default)]
    pub logged_in_at: Option<String>,
    /// The device id the bank may trust after a Sécur'Pass (`termId` in the
    /// SPA's localStorage, `X-Id-Terminal` on `lastConnect`). Never printed.
    #[serde(default)]
    pub term_id: Option<String>,
    #[serde(default)]
    pub cookies: Vec<Cookie>,
}

impl Session {
    pub fn path(state_dir: &Path) -> PathBuf {
        state_dir.join(SESSION_FILE)
    }

    pub fn load(state_dir: &Path) -> Result<Option<Self>> {
        match std::fs::read_to_string(Self::path(state_dir)) {
            Ok(text) => Ok(Some(serde_json::from_str(&text)?)),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err.into()),
        }
    }

    pub fn save(&self, state_dir: &Path) -> Result<()> {
        create_private_dir(state_dir)?;
        let text = serde_json::to_string_pretty(self)?;
        write_private(&Self::path(state_dir), text.as_bytes())
    }

    /// Keeps every `set-cookie` of a response to `url`.
    pub fn absorb(&mut self, url: &Url, response: &HttpResponse) {
        let now = chrono::Utc::now().timestamp();
        for header in response.header_all("set-cookie") {
            if let Some(cookie) = parse_set_cookie(url, header, now) {
                self.store(cookie, now);
            }
        }
    }

    fn store(&mut self, cookie: Cookie, now: i64) {
        self.cookies.retain(|held| {
            !(held.name == cookie.name && held.domain == cookie.domain && held.path == cookie.path)
        });
        let expired = cookie.expires.is_some_and(|expires| expires <= now);
        if !expired {
            self.cookies.push(cookie);
        }
    }

    /// The `cookie` header for `url`, or `None` when nothing matches.
    pub fn cookie_header(&self, url: &Url) -> Option<String> {
        let host = url.host_str()?.to_ascii_lowercase();
        let path = url.path();
        let now = chrono::Utc::now().timestamp();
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

    pub fn cookie_count(&self) -> usize {
        self.cookies.len()
    }

    /// `name@domain` for each cookie, sorted: schema, not data.
    pub fn cookie_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .cookies
            .iter()
            .map(|cookie| {
                let lifetime = match cookie.expires {
                    None => "session".to_owned(),
                    Some(expires) => {
                        let hours = (expires - chrono::Utc::now().timestamp()) / 3600;
                        format!("{hours} h left")
                    }
                };
                format!("{}@{} ({lifetime})", cookie.name, cookie.domain)
            })
            .collect();
        names.sort();
        names
    }

    pub fn age_minutes(&self) -> Option<i64> {
        let then = chrono::DateTime::parse_from_rfc3339(self.logged_in_at.as_deref()?).ok()?;
        Some(chrono::Utc::now().signed_duration_since(then).num_minutes())
    }

    pub fn mark_logged_in(&mut self) {
        self.logged_in_at = Some(chrono::Utc::now().to_rfc3339());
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

/// Parses one `set-cookie` value (RFC 6265, the parts a bank uses).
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
                // A host may only set a cookie for itself or a parent domain.
                if host != domain && !host.ends_with(&format!(".{domain}")) {
                    return None;
                }
                cookie.domain = domain;
                cookie.host_only = false;
            }
            "path" if val.starts_with('/') => cookie.path = val.to_owned(),
            "max-age" => max_age = val.parse::<i64>().ok(),
            "expires" => {
                if let Ok(when) = chrono::DateTime::parse_from_rfc2822(val) {
                    cookie.expires = Some(when.timestamp());
                } else if let Ok(when) =
                    chrono::NaiveDateTime::parse_from_str(val, "%a, %d-%b-%Y %H:%M:%S GMT")
                {
                    cookie.expires = Some(when.and_utc().timestamp());
                }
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

/// Writes a file only its owner can read on Unix. The file is *created* with
/// `0600` (not written and then tightened), and a pre-existing one is fixed
/// too. On Windows the file inherits the profile's ACLs.
pub fn write_private(path: &Path, contents: &[u8]) -> Result<()> {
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
    file.write_all(contents)?;
    file.sync_all()?;
    Ok(())
}

/// Creates a directory only its owner can enter on Unix. Missing parents are
/// *created* with `0700` (never the umask's default), and `path` itself is
/// fixed too when it already existed.
pub fn create_private_dir(path: &Path) -> Result<()> {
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
            "no saved session in {}: run `bp-spike login` first",
            state_dir.display()
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(text: &str) -> Url {
        Url::parse(text).expect("a valid URL")
    }

    /// A fresh, empty directory under the system temp dir.
    #[cfg(unix)]
    fn scratch_dir(name: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("a clock after 1970")
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("bp-spike-{name}-{}-{nanos}", std::process::id()));
        std::fs::create_dir(&dir).expect("create the scratch dir");
        dir
    }

    #[cfg(unix)]
    fn mode(path: &Path) -> u32 {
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
        let state_dir = root.join("nested").join(".state");
        let mut session = Session {
            term_id: Some("fake-term-id".to_owned()),
            ..Session::default()
        };
        session.store(
            parse_set_cookie(&url("https://www.example.org/"), "fake=1; Path=/", 0)
                .expect("parse a fake cookie"),
            0,
        );
        session.save(&state_dir).expect("save the session");
        let modes = (
            mode(&root.join("nested")),
            mode(&state_dir),
            mode(&Session::path(&state_dir)),
        );
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(modes, (0o700, 0o700, 0o600));
    }

    #[cfg(unix)]
    #[test]
    fn saving_tightens_an_existing_open_state_dir() {
        use std::os::unix::fs::PermissionsExt as _;

        let state_dir = scratch_dir("session-open-dir");
        std::fs::set_permissions(&state_dir, std::fs::Permissions::from_mode(0o755))
            .expect("open the dir");
        Session::default()
            .save(&state_dir)
            .expect("save the session");
        let modes = (mode(&state_dir), mode(&Session::path(&state_dir)));
        let _ = std::fs::remove_dir_all(&state_dir);
        assert_eq!(modes, (0o700, 0o600));
    }

    #[test]
    fn a_domain_cookie_reaches_sibling_hosts_only() {
        let origin = url("https://99999-auth-iag.banquepopulaire.fr/am/json/authenticate");
        let mut session = Session::default();
        let cookie = parse_set_cookie(
            &origin,
            "fakesession=abc; Domain=.banquepopulaire.fr; Path=/; Secure; HttpOnly",
            0,
        )
        .expect("parse");
        session.store(cookie, 0);
        let host_only =
            parse_set_cookie(&origin, "fakelocal=xyz; Path=/am", 0).expect("parse a host cookie");
        session.store(host_only, 0);

        let sibling = url("https://www.icgauth.banquepopulaire.fr/gsu/sessions");
        assert_eq!(
            session.cookie_header(&sibling).as_deref(),
            Some("fakesession=abc")
        );
        assert_eq!(
            session.cookie_header(&origin).as_deref(),
            Some("fakesession=abc; fakelocal=xyz")
        );
        let elsewhere = url("https://www.example.org/");
        assert_eq!(session.cookie_header(&elsewhere), None);
    }

    #[test]
    fn a_cookie_for_a_foreign_domain_is_refused() {
        let origin = url("https://www.banquepopulaire.fr/");
        assert!(parse_set_cookie(&origin, "x=1; Domain=example.org", 0).is_none());
    }

    #[test]
    fn max_age_zero_deletes_a_cookie() {
        let origin = url("https://www.banquepopulaire.fr/");
        let mut session = Session::default();
        session.store(
            parse_set_cookie(&origin, "x=1; Path=/", 100).expect("set"),
            100,
        );
        assert_eq!(session.cookie_count(), 1);
        session.store(
            parse_set_cookie(&origin, "x=; Path=/; Max-Age=0", 100).expect("delete"),
            100,
        );
        assert_eq!(session.cookie_count(), 0);
    }

    #[test]
    fn path_matching_follows_rfc_6265() {
        assert!(path_matches("/am", "/am/json"));
        assert!(!path_matches("/am", "/amx"));
        assert!(path_matches("/", "/anything"));
    }
}
