// SPDX-License-Identifier: AGPL-3.0-or-later
//! Rule-based transaction categorization engine and the default category
//! catalog.
//!
//! The catalog is flat on purpose: every entry is directly usable, without a
//! parent to organize it. Identity is the stable `key`, never the display
//! name, so the web app can translate it and members can rename their own
//! categories without changing what the data means.
//!
//! [`rule::select_rule`] picks the winning rule for a bank label: higher
//! priority first, then the oldest rule. Matching itself lives in
//! `solde_core_domain` so the store can apply rules inside ingestion.

pub mod rule;

pub use rule::select_rule;

use solde_core_domain::{CategoryColor, CategoryKind};

/// One category of the default catalog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DefaultCategory {
    /// Stable, language-neutral key (`"groceries"`): part of the API contract
    /// once shipped, so never rename one, only add new ones.
    pub key: &'static str,
    /// English fallback, kept in the database for clients without a
    /// translation and for the API.
    pub name: &'static str,
    /// Money in or money out.
    pub kind: CategoryKind,
    /// Palette token.
    pub color: CategoryColor,
}

/// The categories a new household starts with. Broad and easy to scan; every
/// member may add, rename or archive categories afterwards.
pub const DEFAULT_CATEGORIES: &[DefaultCategory] = &[
    DefaultCategory {
        key: "groceries",
        name: "Groceries",
        kind: CategoryKind::Expense,
        color: CategoryColor::Pine,
    },
    DefaultCategory {
        key: "restaurants",
        name: "Restaurants",
        kind: CategoryKind::Expense,
        color: CategoryColor::Ochre,
    },
    DefaultCategory {
        key: "bills",
        name: "Bills",
        kind: CategoryKind::Expense,
        color: CategoryColor::Slate,
    },
    DefaultCategory {
        key: "rent",
        name: "Rent",
        kind: CategoryKind::Expense,
        color: CategoryColor::Violet,
    },
    DefaultCategory {
        key: "transport",
        name: "Transport",
        kind: CategoryKind::Expense,
        color: CategoryColor::Teal,
    },
    DefaultCategory {
        key: "shopping",
        name: "Shopping",
        kind: CategoryKind::Expense,
        color: CategoryColor::Mauve,
    },
    DefaultCategory {
        key: "other_expense",
        name: "Other expense",
        kind: CategoryKind::Expense,
        color: CategoryColor::Slate,
    },
    DefaultCategory {
        key: "salary",
        name: "Salary",
        kind: CategoryKind::Income,
        color: CategoryColor::Pine,
    },
    DefaultCategory {
        key: "capital_income",
        name: "Capital income",
        kind: CategoryKind::Income,
        color: CategoryColor::Teal,
    },
    DefaultCategory {
        key: "other_income",
        name: "Other income",
        kind: CategoryKind::Income,
        color: CategoryColor::Ochre,
    },
];

/// The default catalog, in display order.
pub fn default_categories() -> &'static [DefaultCategory] {
    DEFAULT_CATEGORIES
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_unique_and_language_neutral() {
        let mut keys: Vec<&str> = default_categories().iter().map(|c| c.key).collect();
        let count = keys.len();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), count, "duplicate default category key");
        for category in default_categories() {
            assert!(
                category
                    .key
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c == '_'),
                "key {} must be snake_case ASCII",
                category.key
            );
        }
    }

    #[test]
    fn the_catalog_covers_both_directions() {
        assert!(
            default_categories()
                .iter()
                .any(|c| c.kind == CategoryKind::Expense)
        );
        assert!(
            default_categories()
                .iter()
                .any(|c| c.kind == CategoryKind::Income)
        );
        assert!(default_categories().iter().any(|c| c.key == "groceries"));
        assert!(default_categories().iter().any(|c| c.key == "restaurants"));
    }
}
