// SPDX-License-Identifier: AGPL-3.0-or-later
//! Categorization rules: match the words of a bank label and pick one
//! category, deterministically.
//!
//! # Scope
//!
//! A rule is either:
//!
//! - [`RuleScope::Personal`]: owned by one member, applied only to that
//!   member's own private accounts (an account they are the sole member to
//!   see), never to an account shared with somebody else;
//! - [`RuleScope::Account`]: attached to one shared account, managed by every
//!   member holding `Write` on it. It only applies while the account is
//!   actually shared (more than one member sees it).
//!
//! # Matching
//!
//! Terms are single words, compared whole: `"CARREFOUR"` matches the word
//! `carrefour` but not `carrefourx`. Case, accents and punctuation are folded
//! on both sides (`"Café"` and `"CAFE"` compare equal). [`RuleMatch::All`]
//! requires every selected word, [`RuleMatch::Any`] at least one.
//!
//! Bank labels are untrusted text: they are only ever compared as data.

use std::fmt;
use std::str::FromStr;

use crate::ids::{AccountId, CategoryId, HouseholdId, RuleId, UserId};

/// Longest rule term, in characters, after normalization.
pub const MAX_RULE_TERM_CHARS: usize = 40;

/// Most terms one rule may select.
pub const MAX_RULE_TERMS: usize = 12;

/// Highest priority a rule may carry. Higher wins.
pub const MAX_RULE_PRIORITY: i32 = 1_000;

/// How a rule combines its selected words.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RuleMatch {
    /// Every selected word must appear in the label (AND).
    All,
    /// At least one selected word must appear in the label (OR).
    Any,
}

impl RuleMatch {
    /// Stable wire and storage text (`"all"`, `"any"`).
    pub fn as_str(self) -> &'static str {
        match self {
            RuleMatch::All => "all",
            RuleMatch::Any => "any",
        }
    }
}

impl fmt::Display for RuleMatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for RuleMatch {
    type Err = UnknownRuleValue;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text {
            "all" => Ok(RuleMatch::All),
            "any" => Ok(RuleMatch::Any),
            _ => Err(UnknownRuleValue),
        }
    }
}

/// Who a rule belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RuleScope {
    /// Personal to one member: only their own private accounts.
    Personal(UserId),
    /// Bound to one shared account.
    Account(AccountId),
}

impl RuleScope {
    /// The member a personal rule belongs to, if any.
    pub fn owner(self) -> Option<UserId> {
        match self {
            RuleScope::Personal(owner) => Some(owner),
            RuleScope::Account(_) => None,
        }
    }

    /// The shared account an account rule belongs to, if any.
    pub fn account(self) -> Option<AccountId> {
        match self {
            RuleScope::Account(account) => Some(account),
            RuleScope::Personal(_) => None,
        }
    }
}

/// One categorization rule: a matcher, a target category and a priority.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CategorizationRule {
    /// Stable id.
    pub id: RuleId,
    /// Home the rule belongs to.
    pub household_id: HouseholdId,
    /// Personal or bound to one shared account.
    pub scope: RuleScope,
    /// Category assigned when the rule wins.
    pub category: CategoryId,
    /// Normalized words, each one a single word.
    pub terms: Vec<String>,
    /// AND or OR.
    pub match_mode: RuleMatch,
    /// Higher wins; ties go to the oldest rule.
    pub priority: i32,
}

impl CategorizationRule {
    /// Whether `label` satisfies this rule.
    pub fn matches(&self, label: &str) -> bool {
        matches_terms(&self.terms, self.match_mode, label)
    }
}

/// Splits a bank label into normalized words.
///
/// Words are lowercase, accent-folded and alphanumeric: punctuation and
/// whitespace separate them, and empty pieces are dropped. Repeated words are
/// kept (a rule never depends on their count, so deduplicating would only
/// hide a surprise).
pub fn label_words(label: &str) -> Vec<String> {
    label
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .filter_map(normalize_word)
        .collect()
}

/// Normalizes one word the same way [`label_words`] does. Returns `None` when
/// nothing is left (blank, punctuation only).
pub fn normalize_word(raw: &str) -> Option<String> {
    let folded: String = raw
        .chars()
        .flat_map(char::to_lowercase)
        .map(fold_char)
        .filter(|c: &char| c.is_alphanumeric())
        .collect();
    if folded.is_empty() {
        None
    } else {
        Some(folded)
    }
}

/// Whether `terms` (already normalized) match `label` under `mode`.
///
/// An empty term list never matches: a rule without words would swallow every
/// transaction.
pub fn matches_terms(terms: &[String], mode: RuleMatch, label: &str) -> bool {
    if terms.is_empty() {
        return false;
    }
    let words = label_words(label);
    match mode {
        RuleMatch::All => terms.iter().all(|term| words.contains(term)),
        RuleMatch::Any => terms.iter().any(|term| words.contains(term)),
    }
}

/// The rule that categorizes `label`, if any.
///
/// Higher priority wins; a tie goes to the oldest rule (its id, a UUIDv7,
/// sorts by creation time). The order never depends on the storage order, so
/// two syncs of the same label always agree.
pub fn select_rule<'a>(
    rules: &'a [CategorizationRule],
    label: &str,
) -> Option<&'a CategorizationRule> {
    rules
        .iter()
        .filter(|rule| rule.matches(label))
        .max_by(|left, right| {
            left.priority
                .cmp(&right.priority)
                .then_with(|| right.id.cmp(&left.id))
        })
}

/// Folds common Latin accents so `café` and `cafe` compare equal.
fn fold_char(c: char) -> char {
    match c {
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' => 'a',
        'ç' => 'c',
        'è' | 'é' | 'ê' | 'ë' => 'e',
        'ì' | 'í' | 'î' | 'ï' => 'i',
        'ñ' => 'n',
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' => 'o',
        'ù' | 'ú' | 'û' | 'ü' => 'u',
        'ý' | 'ÿ' => 'y',
        other => other,
    }
}

/// Parsing failure for [`RuleMatch`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnknownRuleValue;

impl fmt::Display for UnknownRuleValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("unknown rule value")
    }
}

impl std::error::Error for UnknownRuleValue {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_fold_case_accents_and_punctuation() {
        assert_eq!(
            label_words("CB CARREFOUR MARKET 12/03"),
            vec!["cb", "carrefour", "market", "12", "03"]
        );
        assert_eq!(label_words("Café  -  Crème"), vec!["cafe", "creme"]);
        assert_eq!(label_words("  ,;  "), Vec::<String>::new());
        assert_eq!(normalize_word("ÉTÉ"), Some(String::from("ete")));
        assert_eq!(normalize_word("---"), None);
    }

    #[test]
    fn whole_words_only() {
        let terms = vec![String::from("carrefour")];
        assert!(matches_terms(&terms, RuleMatch::All, "CB CARREFOUR MARKET"));
        assert!(!matches_terms(
            &terms,
            RuleMatch::All,
            "CB CARREFOURX MARKET"
        ));
    }

    #[test]
    fn all_and_any() {
        let terms = vec![String::from("carrefour"), String::from("market")];
        assert!(matches_terms(&terms, RuleMatch::All, "CARREFOUR MARKET"));
        assert!(!matches_terms(&terms, RuleMatch::All, "CARREFOUR CITY"));
        assert!(matches_terms(&terms, RuleMatch::Any, "CARREFOUR CITY"));
        assert!(!matches_terms(&terms, RuleMatch::Any, "LIDL CITY"));
        // No term, no match: a blank rule must never swallow everything.
        assert!(!matches_terms(&[], RuleMatch::Any, "anything"));
        assert!(!matches_terms(&[], RuleMatch::All, "anything"));
    }

    #[test]
    fn rule_matches_through_its_terms() {
        let rule = CategorizationRule {
            id: RuleId::from_u128(1),
            household_id: HouseholdId::from_u128(1),
            scope: RuleScope::Personal(UserId::from_u128(1)),
            category: CategoryId::from_u128(1),
            terms: vec![String::from("lidl")],
            match_mode: RuleMatch::Any,
            priority: 10,
        };
        assert!(rule.matches("LIDL PARIS"));
        assert!(!rule.matches("CARREFOUR"));
    }

    #[test]
    fn match_mode_round_trips() {
        for mode in [RuleMatch::All, RuleMatch::Any] {
            assert_eq!(mode.as_str().parse(), Ok(mode));
        }
        assert_eq!("some".parse::<RuleMatch>(), Err(UnknownRuleValue));
    }

    #[test]
    fn scopes_expose_their_owner_or_account() {
        let owner = UserId::from_u128(1);
        let account = AccountId::from_u128(2);
        assert_eq!(RuleScope::Personal(owner).owner(), Some(owner));
        assert_eq!(RuleScope::Personal(owner).account(), None);
        assert_eq!(RuleScope::Account(account).account(), Some(account));
        assert_eq!(RuleScope::Account(account).owner(), None);
    }
}
