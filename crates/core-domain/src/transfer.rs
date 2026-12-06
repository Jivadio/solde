// SPDX-License-Identifier: AGPL-3.0-or-later
//! Internal transfers: money moving between two accounts of one household.
//!
//! A transfer is a pair of booked transactions on two different accounts of
//! the household, with opposite amounts in the same currency, booked at most
//! [`TRANSFER_WINDOW_DAYS`] days apart. Each transaction belongs to at most
//! one pair. A transfer is neither spending nor income: the money stays in
//! the household.
//!
//! # The non-leak rule
//!
//! Pairing looks at every account of the household, including accounts a
//! given member cannot see. What a member is then shown is decided per
//! member, at read time: the counterpart when they can see its account,
//! otherwise only "internal transfer (account not visible)", with no account,
//! label, date or amount of the other side.
//!
//! Manual transactions are typed by a member, so they could be used as a
//! probe: enter `-123.45` on your own account and watch whether it turns into
//! a hidden transfer. [`pair_transfers`] therefore only pairs a manual
//! transaction with an account that every member holding any grant on the
//! manual transaction's account can already see. Readers count too, not only
//! writers: a writer who demotes themselves (or is demoted) to read keeps
//! seeing the entries they typed, so pairing them later must not teach them
//! anything either. Bank-imported transactions come from the bank, not from
//! a member, and pair freely.

use std::collections::{BTreeMap, BTreeSet};

use crate::date::Date;
use crate::household::AccountAccess;
use crate::ids::{AccountId, TransactionId, UserId};
use crate::money::Money;

/// Largest gap, in days, between the two booking dates of a transfer.
pub const TRANSFER_WINDOW_DAYS: i64 = 3;

/// A booked transaction that may still be paired.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransferCandidate {
    pub id: TransactionId,
    pub account_id: AccountId,
    pub booking_date: Date,
    /// Signed amount (negative is money out).
    pub amount: Money,
    /// Entered by a member rather than imported from a bank.
    pub manual: bool,
}

/// A detected transfer: the money left `outflow` and arrived as `inflow`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TransferPair {
    pub outflow: TransactionId,
    pub inflow: TransactionId,
}

/// Pairs the candidates into transfers, one-to-one and deterministically.
///
/// `accesses` are the household's grants; they decide which manual
/// transactions may pair (see the [module docs](self)). Candidates should be
/// booked and not paired yet; zero amounts never pair.
///
/// Outflows are taken in booking order (then id). Each takes the closest
/// inflow by date among those still free, then the oldest by id, so the same
/// input always gives the same pairs.
pub fn pair_transfers(
    candidates: &[TransferCandidate],
    accesses: &[AccountAccess],
) -> Vec<TransferPair> {
    // Group by currency and absolute amount: only those can ever pair.
    type Group<'a> = (Vec<&'a TransferCandidate>, Vec<&'a TransferCandidate>);
    let mut groups: BTreeMap<(String, i64), Group<'_>> = BTreeMap::new();
    for candidate in candidates {
        let minor = candidate.amount.amount_minor();
        let Some(magnitude) = minor.checked_abs() else {
            continue;
        };
        if magnitude == 0 {
            continue;
        }
        let entry = groups
            .entry((candidate.amount.currency().as_str().to_owned(), magnitude))
            .or_default();
        if minor < 0 {
            entry.0.push(candidate);
        } else {
            entry.1.push(candidate);
        }
    }

    let access = Visibility::new(accesses);
    let mut pairs = Vec::new();
    for (_, (mut outflows, mut inflows)) in groups {
        outflows.sort_by_key(|c| (c.booking_date, c.id));
        inflows.sort_by_key(|c| (c.booking_date, c.id));
        let mut taken = vec![false; inflows.len()];
        for outflow in outflows {
            let best = inflows
                .iter()
                .enumerate()
                .filter(|(index, _)| !taken[*index])
                .filter(|(_, inflow)| inflow.account_id != outflow.account_id)
                .filter_map(|(index, inflow)| {
                    let gap = outflow.booking_date.days_until(inflow.booking_date).abs();
                    (gap <= TRANSFER_WINDOW_DAYS).then_some((gap, inflow.id, index))
                })
                .filter(|(_, _, index)| access.may_pair(outflow, inflows[*index]))
                .min();
            if let Some((_, _, index)) = best {
                taken[index] = true;
                pairs.push(TransferPair {
                    outflow: outflow.id,
                    inflow: inflows[index].id,
                });
            }
        }
    }
    pairs
}

/// Who sees each account, from explicit grants (any permission).
struct Visibility {
    viewers: BTreeMap<AccountId, BTreeSet<UserId>>,
}

impl Visibility {
    fn new(accesses: &[AccountAccess]) -> Self {
        let mut viewers: BTreeMap<AccountId, BTreeSet<UserId>> = BTreeMap::new();
        for access in accesses {
            viewers
                .entry(access.account_id)
                .or_default()
                .insert(access.user_id);
        }
        Visibility { viewers }
    }

    fn may_pair(&self, a: &TransferCandidate, b: &TransferCandidate) -> bool {
        self.manual_side_allowed(a, b.account_id) && self.manual_side_allowed(b, a.account_id)
    }

    /// A manual transaction pairs only with an account that every member
    /// seeing its own account already sees: whoever typed it, and whatever
    /// their permission is now, learns nothing from the pairing.
    fn manual_side_allowed(&self, side: &TransferCandidate, other: AccountId) -> bool {
        if !side.manual {
            return true;
        }
        let empty = BTreeSet::new();
        let seeing_other = self.viewers.get(&other).unwrap_or(&empty);
        self.viewers
            .get(&side.account_id)
            .unwrap_or(&empty)
            .iter()
            .all(|member| seeing_other.contains(member))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::household::Permission;
    use crate::money::Currency;

    const ALICE: UserId = user(1);
    const BOB: UserId = user(2);
    const ALICE_PRIVATE: AccountId = account(10);
    const BOB_PRIVATE: AccountId = account(11);
    const JOINT: AccountId = account(12);

    const fn user(n: u128) -> UserId {
        UserId::from_u128(n)
    }

    const fn account(n: u128) -> AccountId {
        AccountId::from_u128(n)
    }

    fn day(n: i32) -> Date {
        Date::from_days_since_epoch(20_000 + n)
    }

    fn tx(id: u128, account_id: AccountId, date: i32, minor: i64) -> TransferCandidate {
        TransferCandidate {
            id: TransactionId::from_u128(id),
            account_id,
            booking_date: day(date),
            amount: Money::from_minor(minor, Currency::EUR),
            manual: false,
        }
    }

    fn manual(candidate: TransferCandidate) -> TransferCandidate {
        TransferCandidate {
            manual: true,
            ..candidate
        }
    }

    fn grant(account_id: AccountId, user_id: UserId, permission: Permission) -> AccountAccess {
        AccountAccess {
            account_id,
            user_id,
            permission,
        }
    }

    /// Alice and Bob each own a private account and share a joint one.
    fn household() -> Vec<AccountAccess> {
        vec![
            grant(ALICE_PRIVATE, ALICE, Permission::Owner),
            grant(BOB_PRIVATE, BOB, Permission::Owner),
            grant(JOINT, ALICE, Permission::Owner),
            grant(JOINT, BOB, Permission::Write),
        ]
    }

    fn pair(outflow: u128, inflow: u128) -> TransferPair {
        TransferPair {
            outflow: TransactionId::from_u128(outflow),
            inflow: TransactionId::from_u128(inflow),
        }
    }

    #[test]
    fn opposite_amounts_within_three_days_pair() {
        let candidates = [tx(1, ALICE_PRIVATE, 0, -50_000), tx(2, JOINT, 3, 50_000)];
        assert_eq!(pair_transfers(&candidates, &household()), [pair(1, 2)]);
        // The credit may also be booked before the debit.
        let candidates = [tx(1, ALICE_PRIVATE, 3, -50_000), tx(2, JOINT, 0, 50_000)];
        assert_eq!(pair_transfers(&candidates, &household()), [pair(1, 2)]);
    }

    #[test]
    fn four_days_apart_is_not_a_transfer() {
        let candidates = [tx(1, ALICE_PRIVATE, 0, -50_000), tx(2, JOINT, 4, 50_000)];
        assert!(pair_transfers(&candidates, &household()).is_empty());
    }

    #[test]
    fn amounts_currencies_and_accounts_must_differ_correctly() {
        let mut usd = tx(2, JOINT, 0, 50_000);
        usd.amount = Money::from_minor(50_000, Currency::USD);
        let candidates = [
            tx(1, ALICE_PRIVATE, 0, -50_000),
            usd,
            tx(3, JOINT, 0, 49_999),
            tx(4, ALICE_PRIVATE, 0, 50_000),
            tx(5, JOINT, 0, -50_000),
        ];
        // 1 cannot take USD, a different amount, or its own account; it pairs
        // with nothing, while 5 (joint) pairs with 4 (Alice's private).
        assert_eq!(pair_transfers(&candidates, &household()), [pair(5, 4)]);
        assert!(
            pair_transfers(
                &[tx(1, JOINT, 0, 0), tx(2, ALICE_PRIVATE, 0, 0)],
                &household()
            )
            .is_empty()
        );
    }

    #[test]
    fn same_account_never_pairs() {
        let candidates = [tx(1, JOINT, 0, -1_000), tx(2, JOINT, 0, 1_000)];
        assert!(pair_transfers(&candidates, &household()).is_empty());
    }

    #[test]
    fn pairing_is_one_to_one_and_prefers_the_closest_date() {
        let candidates = [
            tx(1, ALICE_PRIVATE, 0, -2_000),
            tx(2, BOB_PRIVATE, 1, -2_000),
            tx(3, JOINT, 2, 2_000),
            tx(4, JOINT, 0, 2_000),
        ];
        // Outflow 1 (day 0) takes the inflow of day 0; outflow 2 the other.
        assert_eq!(
            pair_transfers(&candidates, &household()),
            [pair(1, 4), pair(2, 3)]
        );
        // A third outflow finds nothing left.
        let mut more = candidates.to_vec();
        more.push(tx(5, BOB_PRIVATE, 0, -2_000));
        assert_eq!(pair_transfers(&more, &household()).len(), 2);
    }

    #[test]
    fn the_result_does_not_depend_on_input_order() {
        let mut candidates = vec![
            tx(1, ALICE_PRIVATE, 0, -2_000),
            tx(2, BOB_PRIVATE, 0, -2_000),
            tx(3, JOINT, 1, 2_000),
            tx(4, JOINT, 1, 2_000),
        ];
        let forward = pair_transfers(&candidates, &household());
        candidates.reverse();
        assert_eq!(pair_transfers(&candidates, &household()), forward);
        assert_eq!(forward, [pair(1, 3), pair(2, 4)]);
    }

    #[test]
    fn bank_transactions_pair_across_any_household_accounts() {
        // Bob cannot see Alice's private account; the bank rows still pair.
        let candidates = [
            tx(1, ALICE_PRIVATE, 0, -7_500),
            tx(2, BOB_PRIVATE, 1, 7_500),
        ];
        assert_eq!(pair_transfers(&candidates, &household()), [pair(1, 2)]);
    }

    #[test]
    fn a_manual_transaction_cannot_probe_a_hidden_account() {
        // Bob types a transaction on the joint account (he writes on it):
        // Alice's private account is hidden from him, so it must not pair.
        let probe = [
            manual(tx(1, JOINT, 0, -12_345)),
            tx(2, ALICE_PRIVATE, 0, 12_345),
        ];
        assert!(pair_transfers(&probe, &household()).is_empty());
        // Same on his own private account.
        let probe = [
            manual(tx(1, BOB_PRIVATE, 0, -12_345)),
            tx(2, ALICE_PRIVATE, 0, 12_345),
        ];
        assert!(pair_transfers(&probe, &household()).is_empty());
    }

    #[test]
    fn a_manual_transaction_pairs_with_accounts_its_viewers_see() {
        // Alice's manual entry on her private account, against the joint
        // account she sees: allowed.
        let candidates = [manual(tx(1, ALICE_PRIVATE, 0, -900)), tx(2, JOINT, 0, 900)];
        assert_eq!(pair_transfers(&candidates, &household()), [pair(1, 2)]);
        // Bob's manual entry on his private account against the joint one.
        let candidates = [manual(tx(1, BOB_PRIVATE, 0, -900)), tx(2, JOINT, 0, 900)];
        assert_eq!(pair_transfers(&candidates, &household()), [pair(1, 2)]);
        // A reader of the manual transaction's account counts too: they may
        // have typed it before being demoted to read.
        let mut grants = household();
        grants.push(grant(ALICE_PRIVATE, BOB, Permission::Read));
        let candidates = [
            manual(tx(1, ALICE_PRIVATE, 0, -900)),
            tx(2, BOB_PRIVATE, 0, 900),
        ];
        assert!(pair_transfers(&candidates, &grants).is_empty());
        grants.push(grant(BOB_PRIVATE, ALICE, Permission::Read));
        assert_eq!(pair_transfers(&candidates, &grants), [pair(1, 2)]);
    }

    #[test]
    fn demoting_yourself_to_read_does_not_open_a_probe() {
        // Bob typed a guess on his own account, then made Alice its owner and
        // demoted himself to read: he still sees the guess, so it must not
        // pair with Alice's private account.
        let grants = vec![
            grant(ALICE_PRIVATE, ALICE, Permission::Owner),
            grant(BOB_PRIVATE, ALICE, Permission::Owner),
            grant(BOB_PRIVATE, BOB, Permission::Read),
        ];
        let probe = [
            manual(tx(1, BOB_PRIVATE, 0, -271_828)),
            tx(2, ALICE_PRIVATE, 0, 271_828),
        ];
        assert!(pair_transfers(&probe, &grants).is_empty());
        // Once Bob has no access at all, he cannot see the guess any more.
        let grants = vec![
            grant(ALICE_PRIVATE, ALICE, Permission::Owner),
            grant(BOB_PRIVATE, ALICE, Permission::Owner),
        ];
        assert_eq!(pair_transfers(&probe, &grants), [pair(1, 2)]);
    }

    #[test]
    fn extreme_amounts_do_not_overflow() {
        let candidates = [tx(1, JOINT, 0, i64::MIN), tx(2, ALICE_PRIVATE, 0, i64::MAX)];
        assert!(pair_transfers(&candidates, &household()).is_empty());
    }
}
