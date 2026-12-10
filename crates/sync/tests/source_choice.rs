// SPDX-License-Identifier: AGPL-3.0-or-later
//! AC4, first half: a direct connector that stays broken never moves the
//! bank to Enable Banking by itself.
//!
//! Fake Bank replays its `broken` scenario (the accounts endpoint changed
//! shape) every day for 7 simulated days, through scheduled (unattended)
//! syncs. With an Enable Banking connection: no source change, no Enable
//! Banking import, one notification and a standing proposal. Without one:
//! the proposal offers to set it up, and no connection is created.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use solde_connector_fake_bank::FakeBank;
use solde_connector_sdk::testkit::{block_on, full_sync, replay_env};
use solde_connector_sdk::{
    BankConnector, Capabilities, ConnectorError, ConnectorManifest, LoginContext, LoginOutcome,
    NaiveDate, RemoteAccount, RemoteAccountId, RemoteTransaction, SessionBlob, Stability,
    async_trait,
};
use solde_sync::source::{
    BankSource, DirectHealth, EnableBankingOffer, SourceNotice, SwitchError, SwitchProposal,
    SyncSource,
};

/// Stands in for the Enable Banking connector (a placeholder for now) and
/// counts every call: any call would be an import.
#[derive(Default)]
struct CountingEnableBanking {
    calls: AtomicUsize,
}

impl CountingEnableBanking {
    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn hit(&self) {
        self.calls.fetch_add(1, Ordering::SeqCst);
    }
}

#[async_trait]
impl BankConnector for CountingEnableBanking {
    fn manifest(&self) -> ConnectorManifest {
        ConnectorManifest {
            id: "enable-banking-test-double",
            display_name: "Enable Banking (test double)",
            capabilities: Capabilities::none().with_accounts().with_transactions(),
            credential_fields: Vec::new(),
            setup_flow: "generic",
            stability: Stability::Experimental,
        }
    }

    async fn login(
        &self,
        _ctx: &LoginContext<'_>,
        _prev: Option<SessionBlob>,
    ) -> Result<LoginOutcome, ConnectorError> {
        self.hit();
        Ok(LoginOutcome::new(SessionBlob::new(
            b"test-double-session".to_vec(),
        )))
    }

    async fn accounts(&self, _s: &SessionBlob) -> Result<Vec<RemoteAccount>, ConnectorError> {
        self.hit();
        Ok(Vec::new())
    }

    async fn transactions(
        &self,
        _s: &SessionBlob,
        _account: &RemoteAccountId,
        _since: NaiveDate,
    ) -> Result<Vec<RemoteTransaction>, ConnectorError> {
        self.hit();
        Ok(Vec::new())
    }
}

fn day(d: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 1, d).expect("valid test date")
}

/// Fake Bank on `today`, with its accounts endpoint broken.
fn broken_fake_bank(today: NaiveDate) -> FakeBank {
    let fixtures =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../connectors/fake-bank/fixtures");
    let (env, _) = replay_env(&[fixtures.join("day1"), fixtures.join("broken")], today);
    FakeBank::new(env).expect("connector")
}

/// A saved session the bank still accepts, so the scheduled sync gets past
/// the login without any 2FA.
fn saved_session() -> SessionBlob {
    SessionBlob::new(br#"{"token":"tok-test","valid_until":"2026-12-31"}"#.to_vec())
}

struct Week {
    notices: Vec<SourceNotice>,
    proposals: Vec<Option<SwitchProposal>>,
}

/// Seven daily scheduled syncs, from 2026-01-16 on.
fn broken_week(source: &mut BankSource, enable_banking: Option<&CountingEnableBanking>) -> Week {
    let mut week = Week {
        notices: Vec::new(),
        proposals: Vec::new(),
    };
    for d in 16..=22 {
        let today = day(d);
        let direct = broken_fake_bank(today);
        let active = source.active();
        let connector = source
            .connector_for(&direct, enable_banking.map(|eb| eb as &dyn BankConnector))
            .expect("the active source has a connector");
        let ctx = LoginContext::unattended();
        let outcome = block_on(full_sync(connector, &ctx, Some(saved_session()), day(1)));
        let err = outcome.err().expect("the direct connector is broken");
        assert!(matches!(err, ConnectorError::Broken { .. }), "{err:?}");
        assert_eq!(ctx.challenge_attempts(), 0, "a scheduled sync never asks");
        week.notices
            .extend(source.record_outcome(active, today, Err(&err)));
        week.proposals.push(source.proposal());
    }
    week
}

#[test]
fn broken_for_a_week_with_enable_banking() {
    let enable_banking = CountingEnableBanking::default();
    let mut source = BankSource::direct();
    source.set_enable_banking_connected(true);

    let week = broken_week(&mut source, Some(&enable_banking));

    // 0 source change, 0 Enable Banking import.
    assert_eq!(source.active(), SyncSource::Direct);
    assert_eq!(enable_banking.calls(), 0);
    // One notification for the whole episode, and the proposal every day.
    assert_eq!(
        week.notices,
        [SourceNotice::DirectConnectorBroken { since: day(16) }]
    );
    let expected = SwitchProposal {
        broken_since: day(16),
        offer: EnableBankingOffer::Switch,
    };
    assert!(week.proposals.iter().all(|p| *p == Some(expected)));
    assert_eq!(
        source.direct_health(),
        DirectHealth::Broken { since: day(16) }
    );

    // Accepting the proposal is the only way to switch.
    let switch = source
        .switch_on_user_request(SyncSource::EnableBanking)
        .expect("the user accepts the proposal");
    assert_eq!(switch.from, SyncSource::Direct);
    assert_eq!(source.proposal(), None);
    let direct = broken_fake_bank(day(23));
    let next = source
        .connector_for(&direct, Some(&enable_banking))
        .expect("Enable Banking is connected");
    assert_eq!(next.manifest().id, "enable-banking-test-double");
}

#[test]
fn broken_for_a_week_without_enable_banking() {
    let mut source = BankSource::direct();

    let week = broken_week(&mut source, None);

    // 0 Enable Banking connection created; the proposal offers to set one up.
    assert!(!source.has_enable_banking());
    assert_eq!(source.active(), SyncSource::Direct);
    assert_eq!(week.notices.len(), 1);
    assert!(
        week.proposals
            .iter()
            .all(|p| p.map(|p| p.offer) == Some(EnableBankingOffer::SetUp))
    );
    assert_eq!(
        source.switch_on_user_request(SyncSource::EnableBanking),
        Err(SwitchError::NoEnableBankingConnection)
    );
    assert_eq!(source.active(), SyncSource::Direct);
}
