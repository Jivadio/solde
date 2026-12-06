// SPDX-License-Identifier: AGPL-3.0-or-later
//! Internal transfers, as one member may see them.
//!
//! The store pairs transfers across every account of the household (see
//! [`solde_core_domain::transfer`]). This is where the non-leak rule is
//! applied: a member learns the other side only when they can see its
//! account. Otherwise they only learn that the money went to (or came from)
//! another account of the household: no account id, label, date or amount.

use std::collections::{BTreeSet, HashMap};

use solde_core_domain::{AccountId, Transaction, TransactionId};
use solde_storage::Store;

use crate::{ServiceError, Viewer, visible_account_ids};

/// The other side of an internal transfer, as the viewer may see it.
///
/// A transaction that is part of a transfer is neither spending nor income:
/// the money stays in the household.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferCounterpart {
    /// The viewer sees the other side's account.
    Visible {
        account_id: AccountId,
        transaction_id: TransactionId,
    },
    /// The other side is on an account the viewer cannot see. Nothing about
    /// it is revealed.
    Hidden,
}

/// For each of `transactions` that is part of an internal transfer, the
/// other side as `viewer` may see it. Transactions on accounts the viewer
/// cannot see are skipped (callers only pass visible ones anyway).
pub async fn transfer_counterparts(
    store: &dyn Store,
    viewer: &Viewer,
    transactions: &[Transaction],
) -> Result<HashMap<TransactionId, TransferCounterpart>, ServiceError> {
    let mut found = HashMap::new();
    if transactions.is_empty() {
        return Ok(found);
    }
    let visible = visible_account_ids(store, viewer).await?;
    let wanted: BTreeSet<TransactionId> = transactions
        .iter()
        .filter(|transaction| visible.contains_key(&transaction.account_id))
        .map(|transaction| transaction.id)
        .collect();
    let accounts: BTreeSet<AccountId> = transactions
        .iter()
        .map(|transaction| transaction.account_id)
        .filter(|account| visible.contains_key(account))
        .collect();
    let view = |account_id: AccountId, transaction_id: TransactionId| {
        if visible.contains_key(&account_id) {
            TransferCounterpart::Visible {
                account_id,
                transaction_id,
            }
        } else {
            TransferCounterpart::Hidden
        }
    };
    for account in accounts {
        for link in store.list_account_transfers(account).await? {
            if wanted.contains(&link.outflow) {
                found.insert(link.outflow, view(link.inflow_account, link.inflow));
            }
            if wanted.contains(&link.inflow) {
                found.insert(link.inflow, view(link.outflow_account, link.outflow));
            }
        }
    }
    Ok(found)
}
