// SPDX-License-Identifier: AGPL-3.0-or-later
//! Categorization rules: create them from a real transaction, manage them and
//! apply one retroactively after a preview.
//!
//! # Scope
//!
//! - A rule created from a **private account** (one member sees it) is
//!   personal to that member. It only ever applies to their own private
//!   accounts, never to a shared one.
//! - A rule created from a **shared account** belongs to that account. Every
//!   member holding `Write` on it may create, change or delete it, and it
//!   applies only while the account is shared.
//!
//! # Retroactive application
//!
//! Only uncategorized transactions (`category_source = none`) are candidates:
//! a manual categorization is never overwritten, and an earlier rule result is
//! left alone too. The preview computes the same list the apply call uses, over
//! the viewer's visible accounts only.
//!
//! # Untrusted text
//!
//! Bank labels are data. A rule only ever keeps normalized words taken from a
//! label the creator may see, so it cannot be used to probe labels of another
//! member's private transactions.

use solde_core_domain::{
    AccountId, Action, CategorizationRule, Category, CategoryId, CategoryScope, MAX_RULE_PRIORITY,
    MAX_RULE_TERM_CHARS, MAX_RULE_TERMS, RuleMatch, RuleScope, Transaction, TransactionId,
    label_words, normalize_word,
};
use solde_storage::{NewCategorizationRule, RuleChanges, Store};

use crate::categories::ensure_pickable;
use crate::viewer::{Viewer, account_for, visible_account_ids};
use crate::{ServiceError, ValidationError};

/// Most transactions one preview lists (and one apply call changes), overall.
pub const MAX_RULE_PREVIEW: u32 = 1000;

/// A rule to create from a transaction the viewer can see.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewRuleInput {
    /// The transaction whose label supplies the words.
    pub transaction_id: TransactionId,
    pub category: CategoryId,
    /// Words selected by the member (any case: they are normalized).
    pub terms: Vec<String>,
    pub match_mode: RuleMatch,
    pub priority: i32,
}

/// Changes to a rule. `None` leaves a field as it is.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RuleUpdate {
    pub category: Option<CategoryId>,
    pub terms: Option<Vec<String>>,
    pub match_mode: Option<RuleMatch>,
    pub priority: Option<i32>,
}

/// What applying a rule retroactively would change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RulePreview {
    pub rule: CategorizationRule,
    /// Uncategorized transactions matching the rule, newest first.
    pub transactions: Vec<Transaction>,
}

/// The rules the viewer manages: their personal ones, and the rules of the
/// shared accounts where they hold `Write`.
pub async fn list_rules(
    store: &dyn Store,
    viewer: &Viewer,
) -> Result<Vec<CategorizationRule>, ServiceError> {
    let visible = visible_account_ids(store, viewer).await?;
    Ok(store
        .list_rules(viewer.household_id())
        .await?
        .into_iter()
        .filter(|rule| match rule.scope {
            RuleScope::Personal(owner) => owner == viewer.user_id(),
            RuleScope::Account(account) => visible
                .get(&account)
                .is_some_and(|permission| permission.allows(Action::Recategorize)),
        })
        .collect())
}

/// Creates a rule from a transaction the viewer sees. The words must come
/// from that transaction's label; the scope follows the account: personal for
/// a private account, bound to the account when it is shared.
pub async fn create_rule(
    store: &dyn Store,
    viewer: &Viewer,
    input: NewRuleInput,
) -> Result<CategorizationRule, ServiceError> {
    let transaction = store
        .get_transaction(input.transaction_id)
        .await?
        .ok_or(ServiceError::NotFound)?;
    let (account, _) =
        account_for(store, viewer, transaction.account_id, Action::Recategorize).await?;
    if account.household_id != viewer.household_id() {
        return Err(ServiceError::NotFound);
    }
    let shared = is_shared(store, transaction.account_id).await?;
    let scope = if shared {
        RuleScope::Account(transaction.account_id)
    } else {
        RuleScope::Personal(viewer.user_id())
    };
    ensure_category_for_scope(store, viewer, scope, input.category).await?;
    let terms = terms_from_label(&input.terms, &transaction.label)?;
    check_priority(input.priority)?;
    Ok(store
        .create_rule(NewCategorizationRule {
            household_id: viewer.household_id(),
            scope,
            category: input.category,
            terms,
            match_mode: input.match_mode,
            priority: input.priority,
        })
        .await?)
}

/// Changes a rule the viewer manages. The scope never changes.
pub async fn update_rule(
    store: &dyn Store,
    viewer: &Viewer,
    id: solde_core_domain::RuleId,
    update: RuleUpdate,
) -> Result<CategorizationRule, ServiceError> {
    let rule = manageable_rule(store, viewer, id).await?;
    if let Some(category) = update.category {
        ensure_category_for_scope(store, viewer, rule.scope, category).await?;
    }
    let terms = update
        .terms
        .map(|terms| normalized_terms(&terms))
        .transpose()?;
    if let Some(priority) = update.priority {
        check_priority(priority)?;
    }
    Ok(store
        .update_rule(
            rule.id,
            RuleChanges {
                category: update.category,
                terms,
                match_mode: update.match_mode,
                priority: update.priority,
            },
        )
        .await?)
}

/// Deletes a rule the viewer manages. A missing or invisible rule answers
/// [`ServiceError::NotFound`].
pub async fn delete_rule(
    store: &dyn Store,
    viewer: &Viewer,
    id: solde_core_domain::RuleId,
) -> Result<(), ServiceError> {
    manageable_rule(store, viewer, id).await?;
    store.delete_rule(id).await?;
    Ok(())
}

/// The uncategorized transactions a rule would categorize right now, limited
/// to the accounts the viewer may write on. An account rule whose account is
/// no longer shared previews nothing: it is suspended.
pub async fn preview_rule(
    store: &dyn Store,
    viewer: &Viewer,
    id: solde_core_domain::RuleId,
) -> Result<RulePreview, ServiceError> {
    let rule = manageable_rule(store, viewer, id).await?;
    let transactions = eligible_transactions(store, viewer, &rule).await?;
    Ok(RulePreview { rule, transactions })
}

/// Applies a rule to the transactions its preview would list. Returns how
/// many were categorized; a manual categorization landing meanwhile is never
/// overwritten.
pub async fn apply_rule(
    store: &dyn Store,
    viewer: &Viewer,
    id: solde_core_domain::RuleId,
) -> Result<u64, ServiceError> {
    let preview = preview_rule(store, viewer, id).await?;
    let ids: Vec<TransactionId> = preview
        .transactions
        .iter()
        .map(|transaction| transaction.id)
        .collect();
    Ok(store
        .apply_rule(viewer.user_id(), preview.rule.id, &ids)
        .await?)
}

/// Whether an account is shared: more than one member holds a grant on it.
async fn is_shared(store: &dyn Store, account_id: AccountId) -> Result<bool, ServiceError> {
    Ok(store.list_account_access(account_id).await?.len() > 1)
}

/// A rule the viewer manages, or [`ServiceError::NotFound`].
async fn manageable_rule(
    store: &dyn Store,
    viewer: &Viewer,
    id: solde_core_domain::RuleId,
) -> Result<CategorizationRule, ServiceError> {
    let rule = store
        .get_rule(id)
        .await?
        .filter(|rule| rule.household_id == viewer.household_id())
        .ok_or(ServiceError::NotFound)?;
    match rule.scope {
        RuleScope::Personal(owner) if owner == viewer.user_id() => {}
        RuleScope::Personal(_) => return Err(ServiceError::NotFound),
        RuleScope::Account(account) => {
            let permission = visible_account_ids(store, viewer)
                .await?
                .get(&account)
                .copied()
                .ok_or(ServiceError::NotFound)?;
            if !permission.allows(Action::Recategorize) {
                // The rule stays invisible: `list_rules` already hides it, and
                // a 403 would reveal that a rule exists on that account.
                return Err(ServiceError::NotFound);
            }
        }
    }
    Ok(rule)
}

/// The category a rule of `scope` may assign: a private rule may pick the
/// household's categories or the member's own; a shared rule may only pick a
/// household category, which every member of the account can render.
async fn ensure_category_for_scope(
    store: &dyn Store,
    viewer: &Viewer,
    scope: RuleScope,
    id: CategoryId,
) -> Result<Category, ServiceError> {
    match scope {
        RuleScope::Personal(_) => ensure_pickable(store, viewer, id).await,
        RuleScope::Account(_) => {
            let category = store
                .get_category(id)
                .await?
                .filter(|category| category.household_id == viewer.household_id())
                .filter(|category| !category.archived)
                .filter(|category| category.scope == CategoryScope::Household)
                .ok_or(ServiceError::NotFound)?;
            Ok(category)
        }
    }
}

/// Normalizes words taken from a real label and checks each one is there.
fn terms_from_label(raw: &[String], label: &str) -> Result<Vec<String>, ValidationError> {
    let words = label_words(label);
    let mut terms: Vec<String> = Vec::new();
    for term in raw {
        let normalized = normalize_word(term).ok_or(ValidationError::InvalidRuleTerm)?;
        if !words.contains(&normalized) {
            return Err(ValidationError::InvalidRuleTerm);
        }
        if !terms.contains(&normalized) {
            terms.push(normalized);
        }
    }
    check_terms(&terms)?;
    Ok(terms)
}

/// Normalizes a list of words without requiring a source label (updates).
///
/// Each term must be exactly one word: `"carrefour-market"` would normalize to
/// a single `carrefourmarket`, which `label_words` never produces, so the rule
/// would silently never match.
fn normalized_terms(raw: &[String]) -> Result<Vec<String>, ValidationError> {
    let mut terms: Vec<String> = Vec::new();
    for term in raw {
        let normalized = normalize_word(term).ok_or(ValidationError::InvalidRuleTerm)?;
        let words = label_words(term);
        if words.len() != 1 || words[0] != normalized {
            return Err(ValidationError::InvalidRuleTerm);
        }
        if !terms.contains(&normalized) {
            terms.push(normalized);
        }
    }
    check_terms(&terms)?;
    Ok(terms)
}

fn check_terms(terms: &[String]) -> Result<(), ValidationError> {
    if terms.is_empty() {
        return Err(ValidationError::EmptyRuleTerms);
    }
    if terms.len() > MAX_RULE_TERMS {
        return Err(ValidationError::TooManyRuleTerms);
    }
    if terms
        .iter()
        .any(|term| term.chars().count() > MAX_RULE_TERM_CHARS)
    {
        return Err(ValidationError::RuleTermTooLong);
    }
    Ok(())
}

fn check_priority(priority: i32) -> Result<(), ValidationError> {
    if (0..=MAX_RULE_PRIORITY).contains(&priority) {
        Ok(())
    } else {
        Err(ValidationError::InvalidPriority)
    }
}

/// The transactions a rule would categorize now: uncategorized only, on the
/// accounts its scope allows the viewer to write on.
async fn eligible_transactions(
    store: &dyn Store,
    viewer: &Viewer,
    rule: &CategorizationRule,
) -> Result<Vec<Transaction>, ServiceError> {
    let visible = visible_account_ids(store, viewer).await?;
    let accounts: Vec<AccountId> = match rule.scope {
        RuleScope::Personal(_) => {
            let mut accounts = Vec::new();
            for (account, permission) in &visible {
                if permission.allows(Action::Recategorize) && !is_shared(store, *account).await? {
                    accounts.push(*account);
                }
            }
            accounts
        }
        RuleScope::Account(account) => match visible.get(&account) {
            Some(permission)
                if permission.allows(Action::Recategorize) && is_shared(store, account).await? =>
            {
                vec![account]
            }
            _ => Vec::new(),
        },
    };
    let mut transactions = Vec::new();
    for account in accounts {
        let mut candidates = store
            .list_uncategorized_transactions(account, MAX_RULE_PREVIEW)
            .await?;
        candidates.retain(|transaction| rule.matches(&transaction.label));
        transactions.extend(candidates);
    }
    transactions.sort_by(|left, right| {
        right
            .booking_date
            .cmp(&left.booking_date)
            .then_with(|| right.id.cmp(&left.id))
    });
    // One global cap, so the preview and the apply call stay bounded whatever
    // the number of writable accounts.
    transactions.truncate(MAX_RULE_PREVIEW as usize);
    Ok(transactions)
}

/// Extracts the distinct normalized words of a label, for a client that wants
/// to offer them as selectable chips.
pub fn label_word_choices(label: &str) -> Vec<String> {
    let mut words: Vec<String> = Vec::new();
    for word in label_words(label) {
        if !words.contains(&word) {
            words.push(word);
        }
    }
    words
}
