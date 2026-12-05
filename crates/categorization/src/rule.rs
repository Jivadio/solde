// SPDX-License-Identifier: AGPL-3.0-or-later
//! Deterministic rule selection.
//!
//! Rules are pure data (see [`solde_core_domain::CategorizationRule`]); this
//! module re-exports the selector so every caller (services, the web API, the
//! MCP server) shares one ordering. Higher priority wins, and a tie goes to
//! the oldest rule. The order never depends on the query order or on the
//! member asking, so two syncs of the same label always agree.

use solde_core_domain::CategorizationRule;

/// The winning rule for `label`, if any.
///
/// Higher priority wins; a tie goes to the oldest rule. The ordering itself
/// lives in `solde_core_domain` so storage applies the very same one during
/// ingestion.
pub fn select_rule<'a>(
    rules: &'a [CategorizationRule],
    label: &str,
) -> Option<&'a CategorizationRule> {
    solde_core_domain::select_rule(rules, label)
}

#[cfg(test)]
mod tests {
    use super::*;
    use solde_core_domain::{
        AccountId, CategorizationRule, CategoryId, HouseholdId, RuleId, RuleMatch, RuleScope,
        UserId,
    };

    fn rule(id: u128, terms: &[&str], mode: RuleMatch, priority: i32) -> CategorizationRule {
        CategorizationRule {
            id: RuleId::from_u128(id),
            household_id: HouseholdId::from_u128(1),
            scope: RuleScope::Personal(UserId::from_u128(1)),
            category: CategoryId::from_u128(id),
            terms: terms.iter().map(|term| (*term).to_owned()).collect(),
            match_mode: mode,
            priority,
        }
    }

    #[test]
    fn no_rule_matches() {
        assert!(select_rule(&[], "CARREFOUR").is_none());
        assert!(select_rule(&[rule(1, &["lidl"], RuleMatch::Any, 0)], "CARREFOUR").is_none());
    }

    #[test]
    fn higher_priority_wins() {
        let rules = [
            rule(1, &["carrefour"], RuleMatch::Any, 10),
            rule(2, &["carrefour"], RuleMatch::Any, 50),
        ];
        let selected = select_rule(&rules, "CARREFOUR MARKET").expect("a rule matches");
        assert_eq!(selected.category, CategoryId::from_u128(2));
    }

    #[test]
    fn equal_priority_prefers_the_oldest_rule() {
        let rules = [
            rule(2, &["carrefour"], RuleMatch::Any, 10),
            rule(1, &["market"], RuleMatch::Any, 10),
        ];
        let selected = select_rule(&rules, "CARREFOUR MARKET").expect("both rules match");
        assert_eq!(selected.id, RuleId::from_u128(1));
    }

    #[test]
    fn all_versus_any() {
        let rules = [
            rule(1, &["carrefour", "city"], RuleMatch::All, 10),
            rule(2, &["market"], RuleMatch::Any, 20),
        ];
        assert_eq!(
            select_rule(&rules, "CARREFOUR CITY").map(|rule| rule.id),
            Some(RuleId::from_u128(1))
        );
        assert_eq!(
            select_rule(&rules, "CARREFOUR MARKET").map(|rule| rule.id),
            Some(RuleId::from_u128(2))
        );
    }

    #[test]
    fn account_scope_is_just_data() {
        let mut rules = vec![rule(1, &["lidl"], RuleMatch::Any, 0)];
        rules[0].scope = RuleScope::Account(AccountId::from_u128(9));
        assert!(select_rule(&rules, "LIDL").is_some());
    }
}
