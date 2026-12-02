// SPDX-License-Identifier: AGPL-3.0-or-later
//! Account discovery claims: a member's bank connection found an account
//! whose IBAN belongs to another member's private account.
//!
//! The connection's source stays quarantined until the account's owner
//! decides: nothing is written into the account and no access is granted
//! meanwhile. The owner sees the claim on their account; the claimant sees
//! only a synthetic placeholder that never reveals the other member's
//! account id, name, balance or transactions.

use solde_core_domain::{AccountClaimId, Action, ClaimStatus, Permission};
use solde_storage::{AccountClaim, Store};

use crate::viewer::account_for;
use crate::{ServiceError, Timestamp, Viewer};

/// A claim as the account's owner sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnedClaim {
    /// The claim; its target is an account the viewer owns.
    pub claim: AccountClaim,
    /// The member whose connection discovered the account.
    pub requester_name: String,
}

/// A claim as the member who made it sees it.
///
/// Deliberately holds no account id, name, balance or transaction: the
/// claimant must not learn anything about another member's private account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingClaim {
    /// The claim to reference in later calls.
    pub id: AccountClaimId,
    /// The IBAN, masked to its last four characters.
    pub iban_masked: String,
    /// Where the owner's decision stands.
    pub status: ClaimStatus,
    /// When the claim was recorded.
    pub created_at: Timestamp,
}

/// The claims on accounts the viewer owns, oldest first.
pub async fn list_claims_for_owner(
    store: &dyn Store,
    viewer: &Viewer,
) -> Result<Vec<OwnedClaim>, ServiceError> {
    let claims = store
        .list_account_claims_for_owner(viewer.household_id(), viewer.user_id())
        .await?;
    let mut owned = Vec::with_capacity(claims.len());
    for claim in claims {
        // The store already filters by ownership; check the gate again so a
        // wrong row can never leak another member's account.
        let Some(target) = claim.target_account_id else {
            continue;
        };
        account_for(store, viewer, target, Action::Share).await?;
        let requester = store
            .get_user(claim.requester_user_id)
            .await?
            .filter(|user| user.household_id == viewer.household_id())
            .ok_or(ServiceError::NotFound)?;
        owned.push(OwnedClaim {
            claim,
            requester_name: requester.name,
        });
    }
    Ok(owned)
}

/// The viewer's own claims, oldest first, as the synthetic placeholder the
/// claimant may see.
pub async fn list_claims_for_requester(
    store: &dyn Store,
    viewer: &Viewer,
) -> Result<Vec<PendingClaim>, ServiceError> {
    let claims = store
        .list_account_claims_for_requester(viewer.household_id(), viewer.user_id())
        .await?;
    Ok(claims
        .into_iter()
        .map(|claim| PendingClaim {
            id: claim.id,
            iban_masked: mask_iban(&claim.iban),
            status: claim.status,
            created_at: claim.created_at,
        })
        .collect())
}

/// Shares the claim's account with the member who asked for it.
///
/// Owners only. Anyone else answers [`ServiceError::NotFound`], exactly like
/// an unknown claim, so the account's existence never leaks. The store checks
/// the ownership again, atomically with the write.
pub async fn accept_claim(
    store: &dyn Store,
    viewer: &Viewer,
    claim_id: AccountClaimId,
    permission: Permission,
) -> Result<(), ServiceError> {
    let claim = claim_for_owner(store, viewer, claim_id).await?;
    let target = claim.target_account_id.ok_or(ServiceError::NotFound)?;
    account_for(store, viewer, target, Action::Share).await?;
    store
        .accept_account_claim(viewer.user_id(), claim_id, permission, chrono::Utc::now())
        .await?;
    Ok(())
}

/// Refuses a claim on the viewer's account: the claimant's source stays
/// quarantined and later syncs ignore the same IBAN for that member.
///
/// Owners only, with the same [`ServiceError::NotFound`] rule as
/// [`accept_claim`].
pub async fn refuse_claim(
    store: &dyn Store,
    viewer: &Viewer,
    claim_id: AccountClaimId,
) -> Result<(), ServiceError> {
    let claim = claim_for_owner(store, viewer, claim_id).await?;
    let target = claim.target_account_id.ok_or(ServiceError::NotFound)?;
    account_for(store, viewer, target, Action::Share).await?;
    store
        .refuse_account_claim(viewer.user_id(), claim_id, chrono::Utc::now())
        .await?;
    Ok(())
}

async fn claim_for_owner(
    store: &dyn Store,
    viewer: &Viewer,
    claim_id: AccountClaimId,
) -> Result<AccountClaim, ServiceError> {
    store
        .get_account_claim(claim_id)
        .await?
        .filter(|claim| claim.household_id == viewer.household_id())
        .ok_or(ServiceError::NotFound)
}

/// The last four characters of a normalized IBAN, e.g. `**** 0123`.
fn mask_iban(iban: &str) -> String {
    let chars: Vec<char> = iban.chars().collect();
    if chars.len() < 4 {
        return "****".to_owned();
    }
    let tail: String = chars[chars.len() - 4..].iter().collect();
    format!("**** {tail}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_masked_iban_keeps_only_the_last_four_characters() {
        assert_eq!(mask_iban("FR7600000000000000000000123"), "**** 0123");
        assert_eq!(mask_iban("ABC"), "****");
        assert_eq!(mask_iban(""), "****");
    }
}
