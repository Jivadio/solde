// SPDX-License-Identifier: AGPL-3.0-or-later
//! Settings, all from the environment so that no credential ever reaches the
//! shell history or a file in the repository.

use std::path::PathBuf;

use solde_connector_sdk::SecretString;

use crate::error::{Error, Result};

/// What every command needs: where the state lives, and the locale the bank is
/// answered in.
pub struct Config {
    /// `Accept-Language` and WebSocket locale, e.g. `fr`.
    pub locale: String,
    /// IANA time zone sent in the device descriptor, e.g. `Europe/Paris`.
    pub timezone: String,
    /// Where `session.json` goes. Gitignored; it holds session cookies.
    pub state_dir: PathBuf,
}

/// The login credentials. Read only by `login`, never by a probe.
pub struct Credentials {
    /// The account's phone number, in the format Trade Republic expects
    /// (international, no spaces). Never printed.
    pub phone: SecretString,
    /// The 4-digit PIN. Never printed.
    pub pin: SecretString,
}

impl Config {
    /// Reads `TR_LOCALE` (default `fr`), `TR_TIMEZONE` (default
    /// `Europe/Paris`) and `TR_STATE_DIR` (default `.state`).
    pub fn from_env() -> Self {
        Self {
            locale: env_or("TR_LOCALE", "fr"),
            timezone: env_or("TR_TIMEZONE", "Europe/Paris"),
            state_dir: PathBuf::from(env_or("TR_STATE_DIR", ".state")),
        }
    }
}

impl Credentials {
    /// Reads `TR_PHONE`, and `TR_PIN` when it is set.
    ///
    /// Trade Republic takes the 4-digit PIN **or** the account password in the
    /// same `pin` field. A password is long enough that an environment variable
    /// leaks it into shell history and process listings, so when `TR_PIN` is
    /// absent the probe asks for it without echoing it.
    pub fn from_env() -> Result<Self> {
        let phone = std::env::var("TR_PHONE")
            .map_err(|_| Error::Usage("TR_PHONE is not set (see README.md)".to_owned()))?;
        if phone.trim().is_empty() {
            return Err(Error::Usage("TR_PHONE must not be empty".to_owned()));
        }
        let secret = match std::env::var("TR_PIN") {
            Ok(value) if !value.trim().is_empty() => value.trim().to_owned(),
            _ => rpassword::prompt_password("Trade Republic PIN or password: ")?,
        };
        if secret.trim().is_empty() {
            return Err(Error::Usage(
                "the PIN or password must not be empty".to_owned(),
            ));
        }
        Ok(Self {
            phone: SecretString::new(phone.trim()),
            pin: SecretString::new(secret.trim()),
        })
    }
}

fn env_or(name: &str, fallback: &str) -> String {
    std::env::var(name)
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| fallback.to_owned())
}
