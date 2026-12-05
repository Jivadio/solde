// SPDX-License-Identifier: AGPL-3.0-or-later
//! Flat budget categories: household-wide or personal to one member.
//!
//! Categories are flat on purpose (no parent or child): each one is directly
//! usable, carries a [`CategoryKind`] so totals can tell money in from money
//! out, and a [`CategoryColor`] picked from the design palette.
//!
//! A household category is shared by every member. A personal category
//! belongs to the member who created it: only they may choose or change it,
//! but its label stays renderable on a transaction of a shared account, so
//! everyone who can see that transaction sees the same categorization.
//!
//! Categories are never deleted: [`Category::archived`] only hides them from
//! the pickers, while past transactions keep pointing at them.

use std::fmt;
use std::str::FromStr;

use crate::ids::{CategoryId, HouseholdId, UserId};

/// Whether a category groups money in or money out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CategoryKind {
    /// Money leaving the household (groceries, rent, ...).
    Expense,
    /// Money coming in (salary, capital income, ...).
    Income,
}

impl CategoryKind {
    /// Stable wire and storage text (`"expense"`, `"income"`).
    pub fn as_str(self) -> &'static str {
        match self {
            CategoryKind::Expense => "expense",
            CategoryKind::Income => "income",
        }
    }
}

impl fmt::Display for CategoryKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Parsing failure for [`CategoryKind`] and [`CategoryColor`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnknownCategoryValue;

impl fmt::Display for UnknownCategoryValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("unknown category value")
    }
}

impl std::error::Error for UnknownCategoryValue {}

impl FromStr for CategoryKind {
    type Err = UnknownCategoryValue;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text {
            "expense" => Ok(CategoryKind::Expense),
            "income" => Ok(CategoryKind::Income),
            _ => Err(UnknownCategoryValue),
        }
    }
}

/// Colors a category may wear. Only these palette tokens are accepted, so a
/// category can never carry a free colour that breaks contrast in either
/// theme (see `DESIGN.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CategoryColor {
    Pine,
    Slate,
    Ochre,
    Violet,
    Teal,
    Mauve,
}

impl CategoryColor {
    /// Every accepted color, in palette order.
    pub const ALL: [CategoryColor; 6] = [
        CategoryColor::Pine,
        CategoryColor::Slate,
        CategoryColor::Ochre,
        CategoryColor::Violet,
        CategoryColor::Teal,
        CategoryColor::Mauve,
    ];

    /// Stable wire and storage text (`"pine"`, `"slate"`, ...).
    pub fn as_str(self) -> &'static str {
        match self {
            CategoryColor::Pine => "pine",
            CategoryColor::Slate => "slate",
            CategoryColor::Ochre => "ochre",
            CategoryColor::Violet => "violet",
            CategoryColor::Teal => "teal",
            CategoryColor::Mauve => "mauve",
        }
    }
}

impl fmt::Display for CategoryColor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for CategoryColor {
    type Err = UnknownCategoryValue;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text {
            "pine" => Ok(CategoryColor::Pine),
            "slate" => Ok(CategoryColor::Slate),
            "ochre" => Ok(CategoryColor::Ochre),
            "violet" => Ok(CategoryColor::Violet),
            "teal" => Ok(CategoryColor::Teal),
            "mauve" => Ok(CategoryColor::Mauve),
            _ => Err(UnknownCategoryValue),
        }
    }
}

/// Who a category belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CategoryScope {
    /// Shared by every member of the household.
    Household,
    /// Personal to one member: only they may choose or manage it.
    Personal(UserId),
}

impl CategoryScope {
    /// Whether the member `user_id` may choose, change or archive it.
    pub fn is_managed_by(self, user_id: UserId) -> bool {
        match self {
            CategoryScope::Household => true,
            CategoryScope::Personal(owner) => owner == user_id,
        }
    }

    /// Whether the member `user_id` may assign it to a transaction: a
    /// household category is everybody's, a personal one its owner's only.
    pub fn is_pickable_by(self, user_id: UserId) -> bool {
        match self {
            CategoryScope::Household => true,
            CategoryScope::Personal(owner) => owner == user_id,
        }
    }

    /// The member a personal category belongs to, if any.
    pub fn owner(self) -> Option<UserId> {
        match self {
            CategoryScope::Household => None,
            CategoryScope::Personal(owner) => Some(owner),
        }
    }
}

/// A custom colour a member picked, `#rrggbb` (lower-case after parsing).
///
/// The palette tokens stay the default and the only values the design system
/// checks; a custom colour is decorative and always shown next to the label,
/// never as the only carrier of meaning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomColor(String);

impl CustomColor {
    /// Parses `#rrggbb` (either case) and normalizes it to lower-case.
    pub fn parse(text: &str) -> Result<Self, UnknownCategoryValue> {
        let bytes = text.as_bytes();
        if bytes.len() != 7 || bytes[0] != b'#' {
            return Err(UnknownCategoryValue);
        }
        if !bytes[1..].iter().all(u8::is_ascii_hexdigit) {
            return Err(UnknownCategoryValue);
        }
        Ok(CustomColor(text.to_ascii_lowercase()))
    }

    /// The `#rrggbb` text, as stored and sent on the wire.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for CustomColor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// One flat budget category.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Category {
    /// Stable id, kept when a personal category is promoted.
    pub id: CategoryId,
    /// Home the category belongs to.
    pub household_id: HouseholdId,
    /// Household-wide or personal.
    pub scope: CategoryScope,
    /// Stable, language-neutral key of a default category (`"groceries"`).
    /// Custom and promoted categories have none.
    pub key: Option<String>,
    /// Display name: the English fallback of a default category, or the label
    /// a member typed (untrusted text, shown as-is by the clients).
    pub name: String,
    /// Money in or money out.
    pub kind: CategoryKind,
    /// Palette token, the default colour.
    pub color: CategoryColor,
    /// A free colour that overrides the palette token when set.
    pub custom_color: Option<CustomColor>,
    /// Hidden from the pickers; past transactions still point at it.
    pub archived: bool,
}

impl Category {
    /// The colour clients show: the custom `#rrggbb` when set, otherwise the
    /// palette token.
    pub fn effective_color(&self) -> &str {
        match &self.custom_color {
            Some(color) => color.as_str(),
            None => self.color.as_str(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_and_colors_round_trip() {
        for kind in [CategoryKind::Expense, CategoryKind::Income] {
            assert_eq!(kind.as_str().parse(), Ok(kind));
        }
        for color in CategoryColor::ALL {
            assert_eq!(color.as_str().parse(), Ok(color));
        }
        assert_eq!(
            "chart-1".parse::<CategoryColor>(),
            Err(UnknownCategoryValue)
        );
        assert_eq!("0".parse::<CategoryKind>(), Err(UnknownCategoryValue));
    }

    #[test]
    fn custom_colors_are_strict_hex() {
        assert_eq!(
            CustomColor::parse("#A1B2C3").map(|color| color.to_string()),
            Ok("#a1b2c3".to_owned())
        );
        for bad in ["a1b2c3", "#12345", "#1234567", "#12345g", "# 12345"] {
            assert!(CustomColor::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn only_the_owner_manages_a_personal_category() {
        let alice = UserId::from_u128(1);
        let bob = UserId::from_u128(2);
        let personal = CategoryScope::Personal(alice);
        assert!(personal.is_managed_by(alice));
        assert!(!personal.is_managed_by(bob));
        assert_eq!(personal.owner(), Some(alice));
        assert!(CategoryScope::Household.is_managed_by(bob));
        assert_eq!(CategoryScope::Household.owner(), None);
    }
}
