// SPDX-License-Identifier: AGPL-3.0-or-later
//! Settings, all from the environment so that no credential ever reaches the
//! shell history or a file in the repository.
//!
//! The password is never read here: `login` and `relogin` ask for the keypad
//! **positions** without echoing them, once the keypad images are on disk.

use std::path::PathBuf;

use solde_connector_sdk::SecretString;

use crate::error::{Error, Result};

/// What every command needs.
pub struct Config {
    /// The regional bank code (`cdetab`), e.g. `10207`. Public: it is part of
    /// the bank's host names.
    pub cdetab: String,
    /// Where `session.json` and the keypad images go. Gitignored.
    pub state_dir: PathBuf,
    /// `typ_srv` of the IAG transaction (`part` for a personal account).
    pub service_type: String,
    /// `enseigne` of the IAG transaction.
    pub brand: String,
    /// Where the as-ext authorization server sends the code back (the
    /// customer area). Only its `code` parameter is read; it is never loaded.
    pub continue_url: String,
    /// Path of the PFM transactions endpoint on the data host.
    pub pfm_path: String,
}

impl Config {
    /// Reads `BP_CDETAB` (default `10207`), `BP_STATE_DIR` (default
    /// `.state`), `BP_TYP_SRV` (default `part`), `BP_BRAND` (default `BP`),
    /// `BP_CONTINUE_URL` and `BP_PFM_PATH`.
    pub fn from_env() -> Result<Self> {
        let cdetab = env_or("BP_CDETAB", "10207");
        if cdetab.len() != 5 || !cdetab.bytes().all(|b| b.is_ascii_digit()) {
            return Err(Error::Usage(
                "BP_CDETAB must be the 5-digit regional bank code".to_owned(),
            ));
        }
        Ok(Self {
            cdetab,
            state_dir: PathBuf::from(env_or("BP_STATE_DIR", ".state")),
            service_type: env_or("BP_TYP_SRV", "part"),
            brand: env_or("BP_BRAND", "BP"),
            continue_url: env_or(
                "BP_CONTINUE_URL",
                "https://www.banquepopulaire.fr/espace-client/",
            ),
            pfm_path: env_or("BP_PFM_PATH", "/bapi/pfm/user/v1.1/transactions"),
        })
    }
}

/// The login identifier (`BP_LOGIN`). Read only by `login` and `relogin`.
pub fn identifier() -> Result<SecretString> {
    let login = match std::env::var("BP_LOGIN") {
        Ok(value) if !value.trim().is_empty() => value,
        _ => rpassword::prompt_password("Banque Populaire identifier: ")?,
    };
    let login = login.trim();
    if login.is_empty() {
        return Err(Error::Usage("the identifier must not be empty".to_owned()));
    }
    Ok(SecretString::new(login))
}

fn env_or(name: &str, fallback: &str) -> String {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| fallback.to_owned())
}
