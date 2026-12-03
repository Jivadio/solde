// SPDX-License-Identifier: AGPL-3.0-or-later
//! Source choice for one bank: the direct connector or Enable Banking.
//!
//! The rules (ADR-0001):
//!
//! - The user picks the source of each bank. Only one source is synced at a
//!   time: the other one, even when it is connected, imports nothing.
//! - There is no automatic failover. When the direct connector breaks
//!   ([`ConnectorError::Broken`]), the user gets one notification and a
//!   proposal to switch to Enable Banking; the source stays the same, however
//!   long the connector stays broken. Without an Enable Banking connection the
//!   proposal offers to set one up, and nothing is created on the user's
//!   behalf.
//! - The source changes only through [`BankSource::switch_on_user_request`],
//!   which the user-facing paths call. Scheduled, background and MCP syncs
//!   only report their outcome with [`BankSource::record_outcome`].
//! - At the switch, the history of the old source and the first fetch of the
//!   new one are reconciled by [`crate::dedup::plan_switch`].
//!
//! [`BankSource`] is the pure state machine; persisting it belongs to the sync
//! jobs.

use solde_connector_sdk::{BankConnector, ConnectorError, NaiveDate};

/// The manifest id of the Enable Banking connector. A connection to it is
/// what "an Enable Banking connection" means for the source choice.
pub const ENABLE_BANKING_CONNECTOR_ID: &str = "enable-banking";

/// Where the transactions of a bank come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SyncSource {
    /// The bank's own connector (`banque-postale`, `fake-bank`...).
    Direct,
    /// The Enable Banking aggregator (PSD2).
    EnableBanking,
}

/// Health of the direct connector, as seen by the syncs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirectHealth {
    Healthy,
    /// The connector reported [`ConnectorError::Broken`] on `since` and has
    /// not succeeded since.
    Broken {
        since: NaiveDate,
    },
}

/// Something the user must be told. Each one is emitted once, when it
/// happens, never again on later syncs of the same episode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceNotice {
    /// The direct connector broke: notify the user, and show
    /// [`BankSource::proposal`].
    DirectConnectorBroken { since: NaiveDate },
    /// The direct connector works again: the proposal is withdrawn.
    DirectConnectorRecovered,
}

/// What the proposal offers when the direct connector is broken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnableBankingOffer {
    /// An Enable Banking connection exists: the user can switch to it.
    Switch,
    /// No Enable Banking connection yet: the user can set one up, then
    /// switch. Nothing is created automatically.
    SetUp,
}

/// "The direct connector is broken: switch to Enable Banking?", shown while
/// the direct connector is the active source and broken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SwitchProposal {
    pub broken_since: NaiveDate,
    pub offer: EnableBankingOffer,
}

/// A source change the user asked for. Hand it, with the old source's
/// transactions and the new source's first fetch, to
/// [`crate::dedup::plan_switch`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceSwitch {
    pub from: SyncSource,
    pub to: SyncSource,
}

/// Why a switch was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwitchError {
    /// The requested source is already the active one.
    AlreadyActive,
    /// Switching to Enable Banking needs an Enable Banking connection first.
    NoEnableBankingConnection,
}

impl std::fmt::Display for SwitchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::AlreadyActive => "this source is already active",
            Self::NoEnableBankingConnection => "no Enable Banking connection for this bank",
        })
    }
}

impl std::error::Error for SwitchError {}

/// The source state of one bank connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BankSource {
    active: SyncSource,
    direct: DirectHealth,
    enable_banking_connected: bool,
}

impl BankSource {
    /// A bank synced through its direct connector, without Enable Banking.
    pub fn direct() -> Self {
        Self {
            active: SyncSource::Direct,
            direct: DirectHealth::Healthy,
            enable_banking_connected: false,
        }
    }

    /// A bank synced through Enable Banking (the user chose it from the
    /// start, or no direct connector exists).
    pub fn enable_banking() -> Self {
        Self {
            active: SyncSource::EnableBanking,
            direct: DirectHealth::Healthy,
            enable_banking_connected: true,
        }
    }

    /// The state as it was saved: the active source, the direct connector's
    /// health, and whether an Enable Banking connection exists.
    pub fn restore(
        active: SyncSource,
        direct: DirectHealth,
        enable_banking_connected: bool,
    ) -> Self {
        Self {
            active,
            direct,
            enable_banking_connected,
        }
    }

    pub fn active(&self) -> SyncSource {
        self.active
    }

    pub fn direct_health(&self) -> DirectHealth {
        self.direct
    }

    pub fn has_enable_banking(&self) -> bool {
        self.enable_banking_connected
    }

    /// The user connected (or disconnected) Enable Banking for this bank.
    /// This alone never changes the active source.
    pub fn set_enable_banking_connected(&mut self, connected: bool) {
        self.enable_banking_connected = connected;
    }

    /// The connector a sync must use: the active source's, and only that one.
    /// `None` when the active source is Enable Banking and no Enable Banking
    /// connector is available.
    pub fn connector_for<'a>(
        &self,
        direct: &'a dyn BankConnector,
        enable_banking: Option<&'a dyn BankConnector>,
    ) -> Option<&'a dyn BankConnector> {
        match self.active {
            SyncSource::Direct => Some(direct),
            SyncSource::EnableBanking if self.enable_banking_connected => enable_banking,
            SyncSource::EnableBanking => None,
        }
    }

    /// Records the outcome of a sync of `source` on `today`, from any trigger
    /// (scheduled, background, MCP or user). Never changes the active source.
    ///
    /// Only [`ConnectorError::Broken`] of the direct connector marks it
    /// broken: an expired session, a needed 2FA, a network error or a rate
    /// limit say nothing about the connector itself. A success clears it.
    pub fn record_outcome(
        &mut self,
        source: SyncSource,
        today: NaiveDate,
        outcome: Result<(), &ConnectorError>,
    ) -> Option<SourceNotice> {
        if source != SyncSource::Direct {
            return None;
        }
        match (outcome, self.direct) {
            (Err(ConnectorError::Broken { .. }), DirectHealth::Healthy) => {
                self.direct = DirectHealth::Broken { since: today };
                (self.active == SyncSource::Direct)
                    .then_some(SourceNotice::DirectConnectorBroken { since: today })
            }
            (Ok(()), DirectHealth::Broken { .. }) => {
                self.direct = DirectHealth::Healthy;
                (self.active == SyncSource::Direct)
                    .then_some(SourceNotice::DirectConnectorRecovered)
            }
            _ => None,
        }
    }

    /// The proposal to show, if any: only while the direct connector is the
    /// active source and broken.
    pub fn proposal(&self) -> Option<SwitchProposal> {
        match (self.active, self.direct) {
            (SyncSource::Direct, DirectHealth::Broken { since }) => Some(SwitchProposal {
                broken_since: since,
                offer: if self.enable_banking_connected {
                    EnableBankingOffer::Switch
                } else {
                    EnableBankingOffer::SetUp
                },
            }),
            _ => None,
        }
    }

    /// Changes the active source. Call it only from an explicit user action
    /// (accepting the proposal, or choosing a source in the settings), never
    /// from a sync. Then reconcile the transactions with
    /// [`crate::dedup::plan_switch`].
    pub fn switch_on_user_request(&mut self, to: SyncSource) -> Result<SourceSwitch, SwitchError> {
        if to == self.active {
            return Err(SwitchError::AlreadyActive);
        }
        if to == SyncSource::EnableBanking && !self.enable_banking_connected {
            return Err(SwitchError::NoEnableBankingConnection);
        }
        let from = self.active;
        self.active = to;
        Ok(SourceSwitch { from, to })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 1, d).expect("valid test date")
    }

    fn broken() -> ConnectorError {
        ConnectorError::broken("unexpected JSON response")
    }

    #[test]
    fn broken_notifies_once_and_never_switches() {
        let mut source = BankSource::direct();
        source.set_enable_banking_connected(true);
        let notices: Vec<_> = (1..=7)
            .filter_map(|d| source.record_outcome(SyncSource::Direct, day(d), Err(&broken())))
            .collect();
        assert_eq!(
            notices,
            [SourceNotice::DirectConnectorBroken { since: day(1) }]
        );
        assert_eq!(source.active(), SyncSource::Direct);
        assert_eq!(
            source.proposal(),
            Some(SwitchProposal {
                broken_since: day(1),
                offer: EnableBankingOffer::Switch
            })
        );
    }

    #[test]
    fn other_errors_do_not_mark_the_connector_broken() {
        let mut source = BankSource::direct();
        for err in [
            ConnectorError::SessionExpired,
            ConnectorError::ScaRequired,
            ConnectorError::AuthFailed,
            ConnectorError::Network("timeout".to_owned()),
            ConnectorError::RateLimited { retry_after: None },
        ] {
            assert_eq!(
                source.record_outcome(SyncSource::Direct, day(1), Err(&err)),
                None
            );
        }
        assert_eq!(source.direct_health(), DirectHealth::Healthy);
        assert_eq!(source.proposal(), None);
    }

    #[test]
    fn recovery_withdraws_the_proposal() {
        let mut source = BankSource::direct();
        source.record_outcome(SyncSource::Direct, day(1), Err(&broken()));
        assert_eq!(
            source.proposal().map(|p| p.offer),
            Some(EnableBankingOffer::SetUp)
        );
        assert_eq!(
            source.record_outcome(SyncSource::Direct, day(2), Ok(())),
            Some(SourceNotice::DirectConnectorRecovered)
        );
        assert_eq!(source.proposal(), None);
        // A new breakage is a new episode: notified again.
        assert_eq!(
            source.record_outcome(SyncSource::Direct, day(3), Err(&broken())),
            Some(SourceNotice::DirectConnectorBroken { since: day(3) })
        );
    }

    #[test]
    fn switch_needs_an_enable_banking_connection() {
        let mut source = BankSource::direct();
        assert_eq!(
            source.switch_on_user_request(SyncSource::EnableBanking),
            Err(SwitchError::NoEnableBankingConnection)
        );
        assert_eq!(
            source.switch_on_user_request(SyncSource::Direct),
            Err(SwitchError::AlreadyActive)
        );
        source.set_enable_banking_connected(true);
        assert_eq!(source.active(), SyncSource::Direct);
        assert_eq!(
            source.switch_on_user_request(SyncSource::EnableBanking),
            Ok(SourceSwitch {
                from: SyncSource::Direct,
                to: SyncSource::EnableBanking
            })
        );
        assert_eq!(source.active(), SyncSource::EnableBanking);
        // And back, also only on request.
        assert!(source.switch_on_user_request(SyncSource::Direct).is_ok());
        assert_eq!(source.active(), SyncSource::Direct);
    }

    #[test]
    fn no_proposal_once_on_enable_banking() {
        let mut source = BankSource::enable_banking();
        // Enable Banking outcomes never touch the direct connector's health.
        assert_eq!(
            source.record_outcome(SyncSource::EnableBanking, day(1), Err(&broken())),
            None
        );
        // A broken direct connector that is not the active source is not
        // worth a notification.
        assert_eq!(
            source.record_outcome(SyncSource::Direct, day(1), Err(&broken())),
            None
        );
        assert_eq!(source.proposal(), None);
        assert_eq!(source.active(), SyncSource::EnableBanking);
    }
}
