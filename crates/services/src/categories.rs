// SPDX-License-Identifier: AGPL-3.0-or-later
//! Flat budget categories: the default catalog, personal and household
//! categories, archiving and promotion.
//!
//! # Rules
//!
//! - The household starts with the default catalog
//!   ([`solde_categorization::default_categories`]): household-wide, with a
//!   stable key clients translate. Seeding is idempotent, so a household
//!   created before categories existed receives it too.
//! - Any member may create personal categories. Only an admin manages the
//!   household's categories.
//! - A category is never deleted through the API, only archived: it leaves
//!   the pickers while the transactions pointing at it keep rendering it.
//!   (Removing a member is not a feature yet; if it ever ships, their
//!   personal categories go with them, as the schema's owner cascade says.)
//! - A transaction has one category. Everyone who can see the transaction
//!   sees the same one, including another member's personal category; only
//!   its owner may pick or change it. Clearing it (`None`) is the shared
//!   categorization, so any member with `Recategorize` may do that.
//! - An admin may promote a personal category to household scope without the
//!   owner's consent: the id, the transactions already using it and the label
//!   stay the same.
//! - Categories of another member that the viewer may not use answer
//!   [`ServiceError::NotFound`], never `Forbidden`, so they never leak.

use std::collections::HashSet;

use solde_categorization::default_categories;
use solde_core_domain::{
    Category, CategoryColor, CategoryId, CategoryKind, CategoryScope, CustomColor, Transaction,
    TransactionId,
};
use solde_storage::{CategoryChanges, NewCategory, Store, StoreError};

use crate::ServiceError;
use crate::ValidationError;
use crate::error::clean_name;
use crate::viewer::Viewer;

/// Longest category name, in characters.
const MAX_CATEGORY_NAME_CHARS: usize = 80;

/// The palette token kept on a category created with a custom colour, so the
/// row always has a theme-aware fallback.
const FALLBACK_PALETTE: CategoryColor = CategoryColor::Slate;

/// A colour a member picked: a palette token, or a free `#rrggbb`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ColorChoice {
    Palette(CategoryColor),
    Custom(CustomColor),
}

impl ColorChoice {
    /// Parses a palette token or `#rrggbb`, as the clients send it.
    pub fn parse(text: &str) -> Result<Self, ValidationError> {
        let text = text.trim();
        if let Ok(color) = text.parse::<CategoryColor>() {
            return Ok(ColorChoice::Palette(color));
        }
        CustomColor::parse(text)
            .map(ColorChoice::Custom)
            .map_err(|_| ValidationError::InvalidColor)
    }

    /// The value clients show (the hex, or the palette token).
    pub fn as_wire(&self) -> &str {
        match self {
            ColorChoice::Palette(color) => color.as_str(),
            ColorChoice::Custom(color) => color.as_str(),
        }
    }
}

/// What a member provides to create a category.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewCategoryInput {
    pub name: String,
    pub kind: CategoryKind,
    pub color: ColorChoice,
}

/// Changes to a category. `None` leaves a field as it is.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CategoryUpdate {
    pub name: Option<String>,
    pub kind: Option<CategoryKind>,
    /// A palette token clears any custom colour; `#rrggbb` sets one.
    pub color: Option<ColorChoice>,
}

/// Adds any default category the household does not have yet. Idempotent, so
/// it runs on every listing and covers households created before schema 7.
async fn ensure_default_categories(
    store: &dyn Store,
    household_id: solde_core_domain::HouseholdId,
) -> Result<(), ServiceError> {
    let existing: HashSet<String> = store
        .list_categories(household_id)
        .await?
        .into_iter()
        .filter_map(|category| category.key)
        .collect();
    for definition in default_categories() {
        if existing.contains(definition.key) {
            continue;
        }
        let created = store
            .create_category(NewCategory {
                household_id,
                scope: CategoryScope::Household,
                key: Some(definition.key.to_owned()),
                name: definition.name.to_owned(),
                kind: definition.kind,
                color: definition.color,
                custom_color: None,
            })
            .await;
        match created {
            Ok(_) | Err(StoreError::Conflict) => {}
            Err(err) => return Err(err.into()),
        }
    }
    Ok(())
}

/// The categories the viewer may pick: the household's and their own
/// personal ones, archived left out. Seeds the default catalog first.
pub async fn list_categories(
    store: &dyn Store,
    viewer: &Viewer,
) -> Result<Vec<Category>, ServiceError> {
    ensure_default_categories(store, viewer.household_id()).await?;
    Ok(store
        .list_categories(viewer.household_id())
        .await?
        .into_iter()
        .filter(|category| !category.archived && category.scope.is_pickable_by(viewer.user_id()))
        .collect())
}

/// The household's categories and the viewer's own, archived included. Admins
/// only: the management view. Another member's personal categories are not
/// listed here; only the ones visible on a transaction are (see
/// [`renderable_category`]).
pub async fn list_all_categories(
    store: &dyn Store,
    viewer: &Viewer,
) -> Result<Vec<Category>, ServiceError> {
    viewer.require_admin()?;
    ensure_default_categories(store, viewer.household_id()).await?;
    Ok(store
        .list_categories(viewer.household_id())
        .await?
        .into_iter()
        .filter(|category| category.scope.is_pickable_by(viewer.user_id()))
        .collect())
}

/// Creates a category shared by the household. Admins only.
pub async fn create_household_category(
    store: &dyn Store,
    viewer: &Viewer,
    input: NewCategoryInput,
) -> Result<Category, ServiceError> {
    viewer.require_admin()?;
    create(store, viewer, CategoryScope::Household, input).await
}

/// Creates a category personal to the viewer. Any member may.
pub async fn create_personal_category(
    store: &dyn Store,
    viewer: &Viewer,
    input: NewCategoryInput,
) -> Result<Category, ServiceError> {
    create(
        store,
        viewer,
        CategoryScope::Personal(viewer.user_id()),
        input,
    )
    .await
}

async fn create(
    store: &dyn Store,
    viewer: &Viewer,
    scope: CategoryScope,
    input: NewCategoryInput,
) -> Result<Category, ServiceError> {
    let name = clean_name(&input.name, MAX_CATEGORY_NAME_CHARS)?;
    let (color, custom_color) = match input.color {
        ColorChoice::Palette(color) => (color, None),
        ColorChoice::Custom(color) => (FALLBACK_PALETTE, Some(color)),
    };
    Ok(store
        .create_category(NewCategory {
            household_id: viewer.household_id(),
            scope,
            key: None,
            name,
            kind: input.kind,
            color,
            custom_color,
        })
        .await?)
}

/// Renames, retypes or recolours a category the viewer manages: an admin for
/// a household category, its owner for a personal one.
pub async fn update_category(
    store: &dyn Store,
    viewer: &Viewer,
    id: CategoryId,
    update: CategoryUpdate,
) -> Result<Category, ServiceError> {
    let category = managed_category(store, viewer, id).await?;
    let name = update
        .name
        .map(|name| clean_name(&name, MAX_CATEGORY_NAME_CHARS))
        .transpose()?;
    let (color, custom_color) = match update.color {
        None => (None, None),
        Some(ColorChoice::Palette(color)) => (Some(color), Some(None)),
        Some(ColorChoice::Custom(color)) => (None, Some(Some(color))),
    };
    Ok(store
        .update_category(
            category.id,
            CategoryChanges {
                name,
                kind: update.kind,
                color,
                custom_color,
            },
        )
        .await?)
}

/// Removes a category from the pickers without touching the transactions
/// pointing at it. Idempotent.
pub async fn archive_category(
    store: &dyn Store,
    viewer: &Viewer,
    id: CategoryId,
) -> Result<Category, ServiceError> {
    let category = managed_category(store, viewer, id).await?;
    Ok(store.archive_category(category.id).await?)
}

/// Shows an archived category in the pickers again. Same permissions as
/// archiving. Idempotent.
pub async fn restore_category(
    store: &dyn Store,
    viewer: &Viewer,
    id: CategoryId,
) -> Result<Category, ServiceError> {
    let category = managed_category(store, viewer, id).await?;
    Ok(store.unarchive_category(category.id).await?)
}

/// Makes a personal category household-wide, in place: it keeps its id, so
/// the transactions already classified with it are unchanged. Admins only,
/// and only from a transaction they can see that uses the category: the
/// promise "promote it from where you saw it" then holds on the server, not
/// just in the UI. Idempotent on a household category.
pub async fn promote_category(
    store: &dyn Store,
    viewer: &Viewer,
    id: CategoryId,
    transaction_id: TransactionId,
) -> Result<Category, ServiceError> {
    viewer.require_admin()?;
    Ok(store
        .promote_category(viewer.user_id(), id, transaction_id)
        .await?)
}

/// Sets or clears the category of a transaction. Needs
/// [`Recategorize`](solde_core_domain::Action::Recategorize) on the account; a category the
/// viewer may not pick answers [`ServiceError::NotFound`]. The store checks
/// both again inside the write transaction, so a revocation, an archive or a
/// promotion landing meanwhile never applies to the write.
///
/// Clearing (`None`) is allowed to anyone holding `Recategorize`: the
/// transaction's category is shared, so a writer who may change it may also
/// remove it, even when it was someone else's personal category.
pub async fn categorize_transaction(
    store: &dyn Store,
    viewer: &Viewer,
    transaction_id: TransactionId,
    category: Option<CategoryId>,
) -> Result<Transaction, ServiceError> {
    Ok(store
        .set_transaction_category(viewer.user_id(), transaction_id, category)
        .await?)
}

/// The category, when the viewer may assign it to a transaction: a live
/// household category, or one of their own personal categories. Anything
/// else answers [`ServiceError::NotFound`].
pub(crate) async fn ensure_pickable(
    store: &dyn Store,
    viewer: &Viewer,
    id: CategoryId,
) -> Result<Category, ServiceError> {
    let category = store
        .get_category(id)
        .await?
        .filter(|category| category.household_id == viewer.household_id())
        .filter(|category| !category.archived)
        .filter(|category| category.scope.is_pickable_by(viewer.user_id()))
        .ok_or(ServiceError::NotFound)?;
    Ok(category)
}

/// Every category of the viewer's household, any scope and archived state.
///
/// For rendering only: a transaction's category must be shown to everyone who
/// can see the transaction, even another member's personal one. Never hand
/// this list to a client as the picker: use [`list_categories`].
pub async fn renderable_categories(
    store: &dyn Store,
    viewer: &Viewer,
) -> Result<Vec<Category>, ServiceError> {
    Ok(store.list_categories(viewer.household_id()).await?)
}

/// One category of the viewer's household, archived or not, for rendering a
/// transaction that points at it.
pub async fn renderable_category(
    store: &dyn Store,
    viewer: &Viewer,
    id: CategoryId,
) -> Result<Option<Category>, ServiceError> {
    Ok(store
        .get_category(id)
        .await?
        .filter(|category| category.household_id == viewer.household_id()))
}

/// The category the viewer manages (admin for the household's, owner for a
/// personal one). Any other id answers [`ServiceError::NotFound`] so another
/// member's personal category never leaks.
async fn managed_category(
    store: &dyn Store,
    viewer: &Viewer,
    id: CategoryId,
) -> Result<Category, ServiceError> {
    let category = store
        .get_category(id)
        .await?
        .filter(|category| category.household_id == viewer.household_id())
        .ok_or(ServiceError::NotFound)?;
    match category.scope {
        CategoryScope::Household => viewer.require_admin()?,
        CategoryScope::Personal(owner) if owner == viewer.user_id() => {}
        CategoryScope::Personal(_) => return Err(ServiceError::NotFound),
    }
    Ok(category)
}
