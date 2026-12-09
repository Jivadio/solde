// SPDX-License-Identifier: AGPL-3.0-or-later
//! Registry of the available connectors.
//!
//! Each [`ConnectorEntry`] carries the connector's manifest and a factory: the
//! app builds one instance per bank connection, with that connection's own
//! [`ConnectorEnv`] (HTTP client and rate limiter, optional browser, clock).
//!
//! Only connectors that actually implement [`BankConnector`] are registered.
//! Enable Banking, Banque Populaire, Trade Republic and La Banque Postale are
//! registered (each behind its `bank-*` feature). `bank-fake` (the demo bank,
//! which always replays its embedded fixtures) is off by default.

// The registry is not a bank connector: it builds the demo bank's replay
// client, which bank crates themselves may not do (crates/connectors/clippy.toml).
#![allow(clippy::disallowed_methods)]

use solde_connector_sdk::{BankConnector, Clock, ConnectorEnv, ConnectorError, ConnectorManifest};

/// Builds one connector instance for one bank connection.
pub type ConnectorFactory = fn(ConnectorEnv) -> Result<Box<dyn BankConnector>, ConnectorError>;

/// A registered connector: what it is, and how to build it.
pub struct ConnectorEntry {
    pub manifest: ConnectorManifest,
    pub build: ConnectorFactory,
}

/// Every enabled connector.
pub fn entries() -> Vec<ConnectorEntry> {
    let entries: [Option<ConnectorEntry>; 5] = [
        #[cfg(feature = "bank-fake")]
        Some(ConnectorEntry {
            manifest: solde_connector_fake_bank::manifest(),
            // The demo bank has no server: it ignores `env` and replays its
            // embedded fixtures with a clock fixed at their date.
            build: |_env| Ok(Box::new(fake_bank_demo()?)),
        }),
        #[cfg(not(feature = "bank-fake"))]
        None,
        #[cfg(feature = "bank-enable-banking")]
        Some(ConnectorEntry {
            manifest: solde_connector_enable_banking::manifest(),
            build: |env| {
                Ok(Box::new(
                    solde_connector_enable_banking::EnableBanking::new(env)?,
                ))
            },
        }),
        #[cfg(not(feature = "bank-enable-banking"))]
        None,
        #[cfg(feature = "bank-banque-populaire")]
        Some(ConnectorEntry {
            manifest: solde_connector_banque_populaire::manifest(),
            build: |env| {
                Ok(Box::new(
                    solde_connector_banque_populaire::BanquePopulaire::new(env)?,
                ))
            },
        }),
        #[cfg(not(feature = "bank-banque-populaire"))]
        None,
        #[cfg(feature = "bank-trade-republic")]
        Some(ConnectorEntry {
            manifest: solde_connector_trade_republic::manifest(),
            build: |env| {
                Ok(Box::new(
                    solde_connector_trade_republic::TradeRepublic::new(env),
                ))
            },
        }),
        #[cfg(not(feature = "bank-trade-republic"))]
        None,
        #[cfg(feature = "bank-banque-postale")]
        Some(ConnectorEntry {
            manifest: solde_connector_banque_postale::manifest(),
            build: |env| {
                Ok(Box::new(
                    solde_connector_banque_postale::BanquePostale::new(env),
                ))
            },
        }),
        #[cfg(not(feature = "bank-banque-postale"))]
        None,
    ];
    entries.into_iter().flatten().collect()
}

/// The demo Fake Bank: embedded fixtures (repeating), clock fixed at their date.
#[cfg(feature = "bank-fake")]
pub fn fake_bank_demo() -> Result<solde_connector_fake_bank::FakeBank, ConnectorError> {
    use solde_connector_fake_bank::{DEMO_TODAY, FakeBank, demo_fixtures};
    use solde_connector_sdk::http::HttpClient;
    use solde_connector_sdk::{Clock, NaiveDate};
    let (y, m, d) = DEMO_TODAY;
    let today =
        NaiveDate::from_ymd_opt(y, m, d).ok_or_else(|| ConnectorError::broken("bad demo date"))?;
    let http = HttpClient::replay(demo_fixtures()?)?;
    FakeBank::new(ConnectorEnv::new(http, Clock::fixed(today)))
}

/// The clock the app must read a connector's dates with, when it is not the
/// system clock: the demo bank replays fixtures recorded on its demo day, so
/// the sessions it hands out expire relative to that day, not today.
pub fn fixed_clock(id: &str) -> Option<Clock> {
    #[cfg(feature = "bank-fake")]
    if id == solde_connector_fake_bank::manifest().id {
        let (y, m, d) = solde_connector_fake_bank::DEMO_TODAY;
        return solde_connector_sdk::NaiveDate::from_ymd_opt(y, m, d).map(Clock::fixed);
    }
    let _ = id;
    None
}

/// The entry with this manifest id, if registered.
pub fn by_id(id: &str) -> Option<ConnectorEntry> {
    entries().into_iter().find(|e| e.manifest.id == id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use solde_connector_sdk::Stability;

    #[test]
    fn ids_are_unique_and_nothing_is_planned() {
        let entries = entries();
        let mut ids: Vec<_> = entries.iter().map(|e| e.manifest.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), entries.len());
        assert!(
            entries
                .iter()
                .all(|e| e.manifest.stability != Stability::Planned)
        );
        #[cfg(feature = "bank-banque-postale")]
        assert!(
            by_id("banque-postale").is_some(),
            "La Banque Postale is registered"
        );
        #[cfg(not(feature = "bank-banque-postale"))]
        assert!(by_id("banque-postale").is_none());
    }

    #[cfg(feature = "bank-banque-populaire")]
    #[test]
    fn banque_populaire_is_registered_without_relogin() {
        use solde_connector_sdk::Tz;
        use solde_connector_sdk::http::{HttpClient, HttpConfig};
        let entry = by_id("banque-populaire").unwrap();
        assert_eq!(entry.manifest.stability, Stability::Experimental);
        // ADR-0005 § 5: declared only once the study proved its three facts.
        assert!(!entry.manifest.capabilities.unattended_relogin);
        let env = ConnectorEnv::new(
            HttpClient::new(HttpConfig::live()).unwrap(),
            Clock::system(Tz::Europe__Paris),
        );
        let connector = (entry.build)(env).unwrap();
        assert_eq!(connector.manifest(), entry.manifest);
    }

    #[cfg(feature = "bank-fake")]
    #[test]
    fn fake_bank_builds() {
        use solde_connector_sdk::http::{HttpClient, HttpConfig};
        use solde_connector_sdk::{Clock, Tz};
        let entry = by_id("fake-bank").unwrap();
        let env = ConnectorEnv::new(
            HttpClient::new(HttpConfig::live()).unwrap(),
            Clock::system(Tz::Europe__Paris),
        );
        let connector = (entry.build)(env).unwrap();
        assert_eq!(connector.manifest(), entry.manifest);
    }

    #[cfg(feature = "bank-fake")]
    #[test]
    fn demo_syncs_offline_repeatedly() {
        use solde_connector_sdk::testkit::{
            Scripted, ScriptedInteraction, block_on, full_sync, interactive,
        };
        use solde_connector_sdk::{CredentialSet, NaiveDate};
        let bank = fake_bank_demo().unwrap();
        for _ in 0..2 {
            let io = ScriptedInteraction::new(vec![Scripted::Code("123456".to_owned())]);
            let creds = CredentialSet::new()
                .with("username", "jane.doe")
                .with("password", "not-a-real-password");
            let since = NaiveDate::from_ymd_opt(2026, 1, 1).unwrap();
            let run = block_on(full_sync(&bank, &interactive(&io, creds), None, since)).unwrap();
            assert_eq!(run.accounts.len(), 3);
        }
    }

    #[cfg(feature = "bank-banque-postale")]
    #[test]
    fn banque_postale_builds() {
        use solde_connector_sdk::http::{HttpClient, HttpConfig};
        use solde_connector_sdk::{Clock, Tz};
        let entry = by_id("banque-postale").unwrap();
        let env = ConnectorEnv::new(
            HttpClient::new(HttpConfig::live()).unwrap(),
            Clock::system(Tz::Europe__Paris),
        );
        let connector = (entry.build)(env).unwrap();
        assert_eq!(connector.manifest(), entry.manifest);
        assert_eq!(
            connector.manifest().stability,
            Stability::Experimental,
            "an undocumented bank stays experimental until validated live"
        );
    }

    #[cfg(not(feature = "bank-fake"))]
    #[test]
    fn fake_bank_is_off_by_default() {
        assert!(by_id("fake-bank").is_none());
        assert!(fixed_clock("fake-bank").is_none());
    }

    #[cfg(feature = "bank-fake")]
    #[test]
    fn the_demo_bank_runs_on_its_demo_day() {
        use solde_connector_sdk::NaiveDate;
        let clock = fixed_clock("fake-bank").unwrap();
        assert_eq!(clock.today(), NaiveDate::from_ymd_opt(2026, 1, 15).unwrap());
        assert!(fixed_clock("banque-postale").is_none());
    }
}
