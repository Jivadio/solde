// SPDX-License-Identifier: AGPL-3.0-or-later
//! AC4, second half: deterministic dedup when the user switches an account
//! from its direct connector to Enable Banking.
//!
//! The fixture set (all invented): 30 distinct transactions in January 2026.
//! The direct connector stored 20 of them (January 1 to 20); Enable Banking's
//! first fetch, from January 11, returns 20 (January 11 to 30). The 10 they
//! share carry different labels on each side and include 2 pairs of identical
//! twins and 3 payments that were pending at the direct connector and are
//! booked at Enable Banking (one on a later date). The switch must import the
//! 10 new ones only: 30 transactions, 0 duplicates.

use std::collections::BTreeSet;

use TransactionStatus::{Booked, Pending};
use solde_connector_sdk::{Currency, NaiveDate, RemoteTransaction, TransactionStatus};
use solde_sync::dedup::{MatchAction, StoredTransaction, SwitchPlan, plan_switch};
use solde_sync::source::{BankSource, SyncSource};

fn day(d: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 1, d).expect("valid test date")
}

/// `(key, day, amount, label, status)` stored from the direct connector.
const STORED: &[(&str, u32, i64, &str, TransactionStatus)] = &[
    // Before Enable Banking's history starts: never touched.
    ("d01", 1, -1_500, "CARD PAYMENT NEWSAGENT", Booked),
    ("d02", 2, -65_000, "STANDING ORDER RENT", Booked),
    ("d03", 3, -350, "CARD PAYMENT COFFEE SHOP", Booked),
    ("d04", 4, -2_399, "DIRECT DEBIT INTERNET", Booked),
    ("d05", 5, -8_740, "CARD PAYMENT SUPERMARKET", Booked),
    ("d06", 6, 4_000, "TRANSFER FROM SAVINGS", Booked),
    ("d07", 7, -1_200, "CARD PAYMENT CINEMA", Booked),
    ("d08", 8, -3_000, "CASH WITHDRAWAL", Booked),
    ("d09", 9, -990, "SUBSCRIPTION MUSIC", Booked),
    ("d10", 10, -4_520, "CARD PAYMENT PHARMACY", Booked),
    // Shared with Enable Banking.
    ("d11", 11, 250_000, "TRANSFER SALARY", Booked),
    ("d12", 12, -4_290, "DIRECT DEBIT ELECTRICITY", Booked),
    ("d13", 13, -350, "CARD PAYMENT COFFEE SHOP", Booked),
    ("d14", 13, -350, "CARD PAYMENT COFFEE SHOP", Booked),
    ("d15", 15, -6_000, "CASH WITHDRAWAL", Booked),
    ("d16", 16, -120, "PARKING METER", Booked),
    ("d17", 16, -120, "PARKING METER", Booked),
    ("d18", 18, -1_250, "CARD PAYMENT SUPERMARKET", Pending),
    ("d19", 19, -4_500, "CARD PAYMENT FUEL STATION", Pending),
    ("d20", 20, -899, "CARD PAYMENT ONLINE SHOP", Pending),
];

/// `(remote_id, day, amount, label, status)` from Enable Banking.
const FETCHED: &[(&str, u32, i64, &str, TransactionStatus)] = &[
    // The same 10 payments, other labels (and dates where banks differ).
    ("eb-0001", 11, 250_000, "Salary January", Booked),
    ("eb-0002", 12, -4_290, "Electricity monthly", Booked),
    ("eb-0003", 13, -350, "Coffee shop", Booked),
    ("eb-0004", 13, -350, "Coffee shop", Booked),
    ("eb-0005", 14, -6_000, "ATM withdrawal", Booked),
    ("eb-0006", 17, -120, "Parking", Booked),
    ("eb-0007", 17, -120, "Parking", Booked),
    ("eb-0008", 18, -1_250, "Supermarket 18/01", Booked),
    ("eb-0009", 19, -4_500, "Fuel station 19/01", Booked),
    // Booked three days after the pending date.
    ("eb-0010", 23, -899, "Online shop", Booked),
    // New. Some repeat an amount from above, too far away to be the same.
    ("eb-0011", 21, -2_399, "Internet provider", Booked),
    ("eb-0012", 22, -1_500, "Newsagent", Booked),
    ("eb-0013", 24, -350, "Coffee shop", Booked),
    ("eb-0014", 25, -120, "Parking", Booked),
    ("eb-0015", 26, -8_740, "Supermarket", Booked),
    ("eb-0016", 27, -2_500, "Bookshop", Booked),
    ("eb-0017", 28, -6_000, "ATM withdrawal", Booked),
    ("eb-0018", 29, -1_990, "Restaurant", Booked),
    ("eb-0019", 30, -350, "Coffee shop", Booked),
    ("eb-0020", 30, -4_100, "Pharmacy", Pending),
];

fn stored() -> Vec<StoredTransaction<&'static str>> {
    STORED
        .iter()
        .map(|&(key, d, amount, label, status)| StoredTransaction {
            key,
            booking_date: day(d),
            value_date: None,
            amount_minor: amount,
            currency: Currency::EUR,
            label: label.to_owned(),
            status,
        })
        .collect()
}

fn fetched() -> Vec<RemoteTransaction> {
    FETCHED
        .iter()
        .map(|&(id, d, amount, label, status)| {
            RemoteTransaction::new(day(d), amount, Currency::EUR, label, status)
                .with_remote_id(Some(id.to_owned()))
        })
        .collect()
}

/// The plan as `(remote id, stored key, action)` pairs and new remote ids,
/// independent of the order of `fetched`.
type Readable = (
    BTreeSet<(String, &'static str, MatchAction)>,
    BTreeSet<String>,
);

fn readable(plan: &SwitchPlan<&'static str>, fetched: &[RemoteTransaction]) -> Readable {
    let id = |i: usize| fetched[i].remote_id.clone().expect("Enable Banking ids");
    (
        plan.matched
            .iter()
            .map(|m| (id(m.fetched), m.stored, m.action))
            .collect(),
        plan.new.iter().map(|&i| id(i)).collect(),
    )
}

#[test]
fn switch_imports_no_duplicate() {
    let mut source = BankSource::direct();
    source.set_enable_banking_connected(true);
    source
        .switch_on_user_request(SyncSource::EnableBanking)
        .expect("the user switches");

    let (stored, fetched) = (stored(), fetched());
    let plan = plan_switch(&stored, &fetched, day(11));
    let (matched, new) = readable(&plan, &fetched);

    let expected_matches = [
        ("eb-0001", "d11", MatchAction::Relink),
        ("eb-0002", "d12", MatchAction::Relink),
        ("eb-0003", "d13", MatchAction::Relink),
        ("eb-0004", "d14", MatchAction::Relink),
        ("eb-0005", "d15", MatchAction::Relink),
        ("eb-0006", "d16", MatchAction::Relink),
        ("eb-0007", "d17", MatchAction::Relink),
        ("eb-0008", "d18", MatchAction::Book),
        ("eb-0009", "d19", MatchAction::Book),
        ("eb-0010", "d20", MatchAction::Book),
    ]
    .map(|(id, key, action)| (id.to_owned(), key, action));
    assert_eq!(matched, BTreeSet::from(expected_matches));
    let expected_new: BTreeSet<String> = (11..=20).map(|n| format!("eb-{n:04}")).collect();
    assert_eq!(new, expected_new);
    assert!(plan.stale_pending.is_empty());

    // Every fetched transaction is accounted for exactly once.
    let mut seen: Vec<usize> = plan.matched.iter().map(|m| m.fetched).collect();
    seen.extend(&plan.new);
    seen.sort_unstable();
    assert_eq!(seen, (0..fetched.len()).collect::<Vec<_>>());

    // After the switch: the 20 stored rows plus the 10 imported ones.
    let keys: BTreeSet<_> = plan.matched.iter().map(|m| m.stored).collect();
    assert_eq!(keys.len(), plan.matched.len(), "one-to-one");
    assert_eq!(stored.len() + plan.new.len(), 30);

    // Both twin pairs are kept as two transactions each.
    let pairs = |a: &str, b: &str| {
        plan.matched
            .iter()
            .filter(|m| m.stored == a || m.stored == b)
            .count()
    };
    assert_eq!(pairs("d13", "d14"), 2);
    assert_eq!(pairs("d16", "d17"), 2);
}

#[test]
fn switch_plan_is_deterministic() {
    let (stored, fetched) = (stored(), fetched());
    let plan = plan_switch(&stored, &fetched, day(11));
    assert_eq!(plan_switch(&stored, &fetched, day(11)), plan);

    // Another input order gives the same pairs.
    let mut stored_rev = stored.clone();
    stored_rev.reverse();
    let mut fetched_rev = fetched.clone();
    fetched_rev.reverse();
    let plan_rev = plan_switch(&stored_rev, &fetched_rev, day(11));
    assert_eq!(readable(&plan_rev, &fetched_rev), readable(&plan, &fetched));
}

#[test]
fn switching_back_matches_the_other_way() {
    // The same reconciliation runs when the user goes back to the direct
    // connector: Enable Banking's rows are stored, the direct fetch is new.
    let stored: Vec<_> = fetched()
        .into_iter()
        .zip(FETCHED)
        .map(|(t, &(id, ..))| StoredTransaction {
            key: id,
            booking_date: t.booking_date,
            value_date: t.value_date,
            amount_minor: t.amount_minor,
            currency: t.currency,
            label: t.label,
            status: t.status,
        })
        .collect();
    let direct: Vec<_> = STORED
        .iter()
        .map(|&(key, d, amount, label, status)| {
            RemoteTransaction::new(day(d), amount, Currency::EUR, label, status)
                .with_remote_id(Some(key.to_owned()))
        })
        .collect();
    let plan = plan_switch(&stored, &direct, day(1));
    assert_eq!(plan.matched.len(), 10);
    assert_eq!(plan.new.len(), 10);
    // Booked at Enable Banking, still pending in this fetch: kept booked.
    assert!(plan.matched.iter().all(|m| m.action == MatchAction::Relink));
    assert_eq!(stored.len() + plan.new.len(), 30);
}
