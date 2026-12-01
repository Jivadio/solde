// SPDX-License-Identifier: AGPL-3.0-or-later
//! Deterministic deduplication when an account's source changes.
//!
//! Day to day, ingestion is exact: a transaction is keyed on its `remote_id`
//! (and twins on their `occurrence_index`). That key means nothing across
//! sources: Enable Banking and a direct connector give the same payment
//! different ids and, usually, different labels. So when the user switches
//! the source of an account ([`crate::source::BankSource::switch_on_user_request`]),
//! and only then (ADR-0001), the first fetch of the new source is matched
//! against the transactions already stored with an approximate rule:
//!
//! - same currency and same amount, always;
//! - dates close enough: at most [`BOOKED_WINDOW_DAYS`] apart when both are
//!   booked, [`PENDING_WINDOW_DAYS`] when one is still pending (a pending
//!   payment is often booked a few days later, at another date). Booking and
//!   value dates are both tried, the closest pair counts;
//! - labels are never required to match; they only break ties (more shared
//!   words wins).
//!
//! Matching is one-to-one, so identical twins (two coffees on the same day)
//! stay two transactions on both sides. Candidates are taken in a fixed order
//! (closest date, same status, most shared label words, then the sorted
//! position of each transaction), so the plan does not depend on the order
//! the inputs come in, and the same inputs always give the same plan.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

use solde_connector_sdk::ids::normalize_label;
use solde_connector_sdk::{Currency, NaiveDate, RemoteTransaction, TransactionStatus};

/// Largest gap, in days, between two booked transactions that can match.
pub const BOOKED_WINDOW_DAYS: i64 = 3;

/// Largest gap, in days, when one side is still pending.
pub const PENDING_WINDOW_DAYS: i64 = 7;

/// A transaction already stored for the account, from the old source.
/// `key` is whatever identifies it in storage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredTransaction<K> {
    pub key: K,
    pub booking_date: NaiveDate,
    pub value_date: Option<NaiveDate>,
    pub amount_minor: i64,
    pub currency: Currency,
    /// Untrusted bank text; only compared, never interpreted.
    pub label: String,
    pub status: TransactionStatus,
}

/// What to do with a stored transaction that matched a fetched one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MatchAction {
    /// Same transaction: keep the stored one, and key it on the new
    /// source's `remote_id` from now on.
    Relink,
    /// The stored one was pending and the new source has it booked: also
    /// take the new source's dates and status.
    Book,
}

/// A stored transaction and the fetched transaction that is the same payment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Matched<K> {
    /// Index in the `fetched` slice given to [`plan_switch`].
    pub fetched: usize,
    pub stored: K,
    pub action: MatchAction,
}

/// The outcome of [`plan_switch`]. Every fetched transaction is in exactly
/// one of `matched` and `new`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwitchPlan<K> {
    /// Already stored: no new row. Sorted by `fetched`.
    pub matched: Vec<Matched<K>>,
    /// Indexes in `fetched` of the transactions to import. Sorted.
    pub new: Vec<usize>,
    /// Stored pending transactions, dated on or after `since`, that the new
    /// source does not know: the old source's pending set is replaced by the
    /// new one's, so these go. Sorted.
    pub stale_pending: Vec<K>,
}

/// Matches the new source's first fetch (`fetched`, from `since` on) against
/// the old source's `stored` transactions of the same account. Stored booked
/// transactions are never removed: those that match nothing stay as they are.
pub fn plan_switch<K: Ord + Clone>(
    stored: &[StoredTransaction<K>],
    fetched: &[RemoteTransaction],
    since: NaiveDate,
) -> SwitchPlan<K> {
    // A fixed order on both sides, independent of the input order. Ties left
    // after these fields are true twins, which are interchangeable.
    let mut stored_order: Vec<usize> = (0..stored.len()).collect();
    stored_order.sort_by(|&a, &b| {
        let (a, b) = (&stored[a], &stored[b]);
        (a.booking_date, a.amount_minor, a.currency.as_str(), &a.key).cmp(&(
            b.booking_date,
            b.amount_minor,
            b.currency.as_str(),
            &b.key,
        ))
    });
    let mut fetched_order: Vec<usize> = (0..fetched.len()).collect();
    fetched_order.sort_by_cached_key(|&i| {
        let t = &fetched[i];
        (
            t.booking_date,
            t.amount_minor,
            t.currency.as_str().to_owned(),
            normalize_label(&t.label),
            t.remote_id.clone(),
            i,
        )
    });

    // Candidates only within the same (currency, amount).
    let mut by_amount: BTreeMap<(&str, i64), Vec<usize>> = BTreeMap::new();
    for (rank, &i) in stored_order.iter().enumerate() {
        let s = &stored[i];
        by_amount
            .entry((s.currency.as_str(), s.amount_minor))
            .or_default()
            .push(rank);
    }

    // (gap, status differs, Reverse(shared words), stored rank, fetched rank)
    let mut candidates = Vec::new();
    for (f_rank, &fi) in fetched_order.iter().enumerate() {
        let f = &fetched[fi];
        let Some(ranks) = by_amount.get(&(f.currency.as_str(), f.amount_minor)) else {
            continue;
        };
        for &s_rank in ranks {
            let s = &stored[stored_order[s_rank]];
            let gap = day_gap(s, f);
            let pending =
                s.status == TransactionStatus::Pending || f.status == TransactionStatus::Pending;
            let window = if pending {
                PENDING_WINDOW_DAYS
            } else {
                BOOKED_WINDOW_DAYS
            };
            if gap <= window {
                candidates.push((
                    gap,
                    s.status != f.status,
                    Reverse(shared_words(&s.label, &f.label)),
                    s_rank,
                    f_rank,
                ));
            }
        }
    }
    candidates.sort_unstable();

    let mut stored_used = vec![false; stored.len()];
    let mut fetched_used = vec![false; fetched.len()];
    let mut matched = Vec::new();
    for (_, _, _, s_rank, f_rank) in candidates {
        let (si, fi) = (stored_order[s_rank], fetched_order[f_rank]);
        if stored_used[si] || fetched_used[fi] {
            continue;
        }
        stored_used[si] = true;
        fetched_used[fi] = true;
        let s = &stored[si];
        let action = if s.status == TransactionStatus::Pending
            && fetched[fi].status == TransactionStatus::Booked
        {
            MatchAction::Book
        } else {
            MatchAction::Relink
        };
        matched.push(Matched {
            fetched: fi,
            stored: s.key.clone(),
            action,
        });
    }
    matched.sort_by_key(|m| m.fetched);

    let new = (0..fetched.len()).filter(|&i| !fetched_used[i]).collect();
    let stale_pending: BTreeSet<K> = stored
        .iter()
        .zip(&stored_used)
        .filter(|(s, used)| {
            !**used && s.status == TransactionStatus::Pending && s.booking_date >= since
        })
        .map(|(s, _)| s.key.clone())
        .collect();
    SwitchPlan {
        matched,
        new,
        stale_pending: stale_pending.into_iter().collect(),
    }
}

/// Smallest gap in days between any date of `s` and any date of `f`.
fn day_gap<K>(s: &StoredTransaction<K>, f: &RemoteTransaction) -> i64 {
    let s_dates = [Some(s.booking_date), s.value_date];
    let f_dates = [Some(f.booking_date), f.value_date];
    s_dates
        .iter()
        .flatten()
        .flat_map(|a| {
            f_dates
                .iter()
                .flatten()
                .map(move |b| (*a - *b).num_days().abs())
        })
        .min()
        .unwrap_or(i64::MAX)
}

/// Number of distinct words of three letters or more the two labels share.
fn shared_words(a: &str, b: &str) -> usize {
    let words = |label: &str| -> BTreeSet<String> {
        normalize_label(label)
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| w.chars().count() >= 3)
            .map(str::to_owned)
            .collect()
    };
    words(a).intersection(&words(b)).count()
}

#[cfg(test)]
mod tests {
    use super::*;
    use TransactionStatus::{Booked, Pending};

    fn day(d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 1, d).expect("valid test date")
    }

    fn stored(
        key: u32,
        d: u32,
        amount: i64,
        label: &str,
        status: TransactionStatus,
    ) -> StoredTransaction<u32> {
        StoredTransaction {
            key,
            booking_date: day(d),
            value_date: None,
            amount_minor: amount,
            currency: Currency::EUR,
            label: label.to_owned(),
            status,
        }
    }

    fn fetched(
        id: &str,
        d: u32,
        amount: i64,
        label: &str,
        status: TransactionStatus,
    ) -> RemoteTransaction {
        RemoteTransaction::new(day(d), amount, Currency::EUR, label, status)
            .with_remote_id(Some(id.to_owned()))
    }

    #[test]
    fn amount_and_currency_must_be_equal() {
        let usd = Currency::new("USD").expect("valid currency");
        let s = [stored(1, 10, -500, "SHOP", Booked)];
        let f = [
            fetched("a", 10, -501, "SHOP", Booked),
            RemoteTransaction::new(day(10), -500, usd, "SHOP", Booked),
        ];
        let plan = plan_switch(&s, &f, day(1));
        assert!(plan.matched.is_empty());
        assert_eq!(plan.new, [0, 1]);
    }

    #[test]
    fn windows_depend_on_status() {
        let s = [
            stored(1, 10, -500, "A", Booked),
            stored(2, 10, -700, "B", Pending),
        ];
        // 4 days apart: too far for booked/booked, fine for pending.
        let f = [
            fetched("a", 14, -500, "A", Booked),
            fetched("b", 14, -700, "B", Booked),
        ];
        let plan = plan_switch(&s, &f, day(1));
        assert_eq!(
            plan.matched,
            [Matched {
                fetched: 1,
                stored: 2,
                action: MatchAction::Book
            }]
        );
        assert_eq!(plan.new, [0]);
    }

    #[test]
    fn value_date_counts() {
        let mut s = stored(1, 10, -500, "A", Booked);
        s.value_date = Some(day(6));
        let f = [fetched("a", 5, -500, "B", Booked)];
        assert_eq!(plan_switch(&[s], &f, day(1)).matched.len(), 1);
    }

    #[test]
    fn labels_break_ties() {
        let s = [
            stored(1, 10, -500, "DIRECT DEBIT ELECTRICITY", Booked),
            stored(2, 10, -500, "DIRECT DEBIT INTERNET", Booked),
        ];
        let f = [
            fetched("a", 10, -500, "Internet provider", Booked),
            fetched("b", 10, -500, "Electricity supplier", Booked),
        ];
        let plan = plan_switch(&s, &f, day(1));
        let pairs: Vec<_> = plan.matched.iter().map(|m| (m.fetched, m.stored)).collect();
        assert_eq!(pairs, [(0, 2), (1, 1)]);
    }

    #[test]
    fn closest_date_wins() {
        let s = [stored(1, 10, -500, "X", Booked)];
        let f = [
            fetched("a", 12, -500, "X", Booked),
            fetched("b", 11, -500, "X", Booked),
        ];
        let plan = plan_switch(&s, &f, day(1));
        assert_eq!(plan.matched[0].fetched, 1);
        assert_eq!(plan.new, [0]);
    }

    #[test]
    fn stale_pending_only_from_since() {
        let s = [
            stored(1, 3, -100, "OLD PENDING", Pending),
            stored(2, 12, -200, "GONE", Pending),
            stored(3, 12, -300, "BOOKED", Booked),
        ];
        let plan = plan_switch(&s, &[], day(10));
        assert_eq!(plan.stale_pending, [2]);
        assert!(plan.matched.is_empty() && plan.new.is_empty());
    }
}
