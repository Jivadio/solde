// SPDX-License-Identifier: AGPL-3.0-or-later
//! Wire types of the REST API (JSON, described in the OpenAPI document).
//!
//! Request types holding a password or token do not implement `Debug`, so
//! they cannot be logged by accident. Responses never carry a password, a
//! password hash or a token hash; a token itself appears only in the one
//! response that creates it.

use chrono::SecondsFormat;
use serde::{Deserialize, Serialize};
use solde_core_domain::{
    AccountAccess, AccountKind, CategorizationRule, Category, CategoryColor, CategoryKind,
    CategoryScope, Household, Permission, Role, RuleMatch, RuleScope, Transaction,
    TransactionStatus, User,
};
use solde_services::{
    ApiToken, BudgetProgress, BudgetTransactions, Invitation, Timestamp, TransferCounterpart,
    VisibleAccount,
};
use utoipa::{IntoParams, ToSchema};

pub(crate) fn timestamp(ts: Timestamp) -> String {
    ts.to_rfc3339_opts(SecondsFormat::Micros, true)
}

// --- Enums ------------------------------------------------------------

/// Instance role of a member.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RoleDto {
    Admin,
    Member,
}

impl From<Role> for RoleDto {
    fn from(role: Role) -> Self {
        match role {
            Role::Admin => RoleDto::Admin,
            Role::Member => RoleDto::Member,
        }
    }
}

impl From<RoleDto> for Role {
    fn from(role: RoleDto) -> Self {
        match role {
            RoleDto::Admin => Role::Admin,
            RoleDto::Member => Role::Member,
        }
    }
}

/// A member's permission on one account.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PermissionDto {
    Read,
    Write,
    Owner,
}

impl From<Permission> for PermissionDto {
    fn from(permission: Permission) -> Self {
        match permission {
            Permission::Read => PermissionDto::Read,
            Permission::Write => PermissionDto::Write,
            Permission::Owner => PermissionDto::Owner,
        }
    }
}

impl From<PermissionDto> for Permission {
    fn from(permission: PermissionDto) -> Self {
        match permission {
            PermissionDto::Read => Permission::Read,
            PermissionDto::Write => Permission::Write,
            PermissionDto::Owner => Permission::Owner,
        }
    }
}

/// Kind of account.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AccountKindDto {
    Checking,
    Savings,
    Investment,
    LifeInsurance,
    Loan,
    Card,
}

impl From<AccountKind> for AccountKindDto {
    fn from(kind: AccountKind) -> Self {
        match kind {
            AccountKind::Checking => AccountKindDto::Checking,
            AccountKind::Savings => AccountKindDto::Savings,
            AccountKind::Investment => AccountKindDto::Investment,
            AccountKind::LifeInsurance => AccountKindDto::LifeInsurance,
            AccountKind::Loan => AccountKindDto::Loan,
            AccountKind::Card => AccountKindDto::Card,
        }
    }
}

impl From<AccountKindDto> for AccountKind {
    fn from(kind: AccountKindDto) -> Self {
        match kind {
            AccountKindDto::Checking => AccountKind::Checking,
            AccountKindDto::Savings => AccountKind::Savings,
            AccountKindDto::Investment => AccountKind::Investment,
            AccountKindDto::LifeInsurance => AccountKind::LifeInsurance,
            AccountKindDto::Loan => AccountKind::Loan,
            AccountKindDto::Card => AccountKind::Card,
        }
    }
}

/// Booking status of a transaction.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TransactionStatusDto {
    Pending,
    Booked,
}

impl From<TransactionStatus> for TransactionStatusDto {
    fn from(status: TransactionStatus) -> Self {
        match status {
            TransactionStatus::Pending => TransactionStatusDto::Pending,
            TransactionStatus::Booked => TransactionStatusDto::Booked,
        }
    }
}

impl From<TransactionStatusDto> for TransactionStatus {
    fn from(status: TransactionStatusDto) -> Self {
        match status {
            TransactionStatusDto::Pending => TransactionStatus::Pending,
            TransactionStatusDto::Booked => TransactionStatus::Booked,
        }
    }
}

// --- Categories -------------------------------------------------------

/// Whether a category groups money in or money out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CategoryKindDto {
    Expense,
    Income,
}

impl From<CategoryKind> for CategoryKindDto {
    fn from(kind: CategoryKind) -> Self {
        match kind {
            CategoryKind::Expense => CategoryKindDto::Expense,
            CategoryKind::Income => CategoryKindDto::Income,
        }
    }
}

impl From<CategoryKindDto> for CategoryKind {
    fn from(kind: CategoryKindDto) -> Self {
        match kind {
            CategoryKindDto::Expense => CategoryKind::Expense,
            CategoryKindDto::Income => CategoryKind::Income,
        }
    }
}

/// Palette token a category wears. Never a free colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CategoryColorDto {
    Pine,
    Slate,
    Ochre,
    Violet,
    Teal,
    Mauve,
}

impl From<CategoryColor> for CategoryColorDto {
    fn from(color: CategoryColor) -> Self {
        match color {
            CategoryColor::Pine => CategoryColorDto::Pine,
            CategoryColor::Slate => CategoryColorDto::Slate,
            CategoryColor::Ochre => CategoryColorDto::Ochre,
            CategoryColor::Violet => CategoryColorDto::Violet,
            CategoryColor::Teal => CategoryColorDto::Teal,
            CategoryColor::Mauve => CategoryColorDto::Mauve,
        }
    }
}

impl From<CategoryColorDto> for CategoryColor {
    fn from(color: CategoryColorDto) -> Self {
        match color {
            CategoryColorDto::Pine => CategoryColor::Pine,
            CategoryColorDto::Slate => CategoryColor::Slate,
            CategoryColorDto::Ochre => CategoryColor::Ochre,
            CategoryColorDto::Violet => CategoryColor::Violet,
            CategoryColorDto::Teal => CategoryColor::Teal,
            CategoryColorDto::Mauve => CategoryColor::Mauve,
        }
    }
}

/// Who a category belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CategoryScopeDto {
    /// Shared by every member of the household.
    Household,
    /// Personal to one member.
    Personal,
}

/// A flat budget category.
#[derive(Debug, Serialize, ToSchema)]
pub struct CategoryDto {
    #[schema(format = Uuid)]
    pub id: String,
    pub scope: CategoryScopeDto,
    /// The member a personal category belongs to.
    #[schema(format = Uuid)]
    pub owner_user_id: Option<String>,
    /// Stable key of a default category, which clients translate.
    pub key: Option<String>,
    /// Display name: translated through `key` when there is one, otherwise a
    /// label typed by a member (untrusted text, display it as-is).
    pub name: String,
    pub kind: CategoryKindDto,
    /// The value clients show: a palette token, or `#rrggbb` for a custom
    /// colour.
    pub color: String,
    /// Hidden from the pickers; past transactions still point at it.
    pub archived: bool,
}

impl From<Category> for CategoryDto {
    fn from(category: Category) -> Self {
        let color = category.effective_color().to_owned();
        CategoryDto {
            id: category.id.to_string(),
            scope: match category.scope {
                CategoryScope::Household => CategoryScopeDto::Household,
                CategoryScope::Personal(_) => CategoryScopeDto::Personal,
            },
            owner_user_id: category.scope.owner().map(|id| id.to_string()),
            key: category.key,
            name: category.name,
            kind: category.kind.into(),
            color,
            archived: category.archived,
        }
    }
}

/// The category of a transaction, included so any reader who may see the
/// transaction can render it without a second request.
#[derive(Debug, Serialize, ToSchema)]
pub struct TransactionCategoryDto {
    #[schema(format = Uuid)]
    pub id: String,
    pub key: Option<String>,
    pub name: String,
    pub kind: CategoryKindDto,
    /// A palette token, or `#rrggbb` for a custom colour.
    pub color: String,
    pub archived: bool,
    /// Household-wide or personal: an admin may promote a personal one.
    pub scope: CategoryScopeDto,
    /// The member a personal category belongs to.
    #[schema(format = Uuid)]
    pub owner_user_id: Option<String>,
}

impl From<Category> for TransactionCategoryDto {
    fn from(category: Category) -> Self {
        let color = category.effective_color().to_owned();
        TransactionCategoryDto {
            id: category.id.to_string(),
            key: category.key,
            name: category.name,
            kind: category.kind.into(),
            color,
            archived: category.archived,
            scope: match category.scope {
                CategoryScope::Household => CategoryScopeDto::Household,
                CategoryScope::Personal(_) => CategoryScopeDto::Personal,
            },
            owner_user_id: category.scope.owner().map(|id| id.to_string()),
        }
    }
}

/// A category to create: personal unless `shared` asks for a household one.
#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateCategoryRequest {
    pub name: String,
    pub kind: CategoryKindDto,
    /// A palette token (`pine`, `slate`, ...) or `#rrggbb`.
    pub color: String,
    /// Household-wide (admins only). Defaults to the caller's own category.
    #[serde(default)]
    pub shared: bool,
}

/// Renames, retypes or recolours a category. Omitted fields stay as they are.
#[derive(Debug, Default, Deserialize, ToSchema)]
pub struct UpdateCategoryRequest {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub kind: Option<CategoryKindDto>,
    /// Omitted: unchanged. A palette token clears a custom colour; `#rrggbb`
    /// sets one.
    #[serde(default)]
    pub color: Option<String>,
}

/// Sets or clears the category of a transaction.
#[derive(Debug, Deserialize, ToSchema)]
pub struct CategorizeTransactionRequest {
    /// `null` clears the category.
    #[serde(default)]
    #[schema(format = Uuid)]
    pub category_id: Option<String>,
}

/// Shares a personal category with the household, from a transaction the
/// admin can see.
#[derive(Debug, Deserialize, ToSchema)]
pub struct PromoteCategoryRequest {
    /// A visible transaction that uses this category.
    #[schema(format = Uuid)]
    pub transaction_id: String,
}

// --- Categorization rules ---------------------------------------------

/// Whether a rule requires every selected word or any one of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RuleMatchDto {
    /// AND: every selected word must appear in the label.
    All,
    /// OR: at least one selected word must appear.
    Any,
}

impl From<RuleMatch> for RuleMatchDto {
    fn from(mode: RuleMatch) -> Self {
        match mode {
            RuleMatch::All => RuleMatchDto::All,
            RuleMatch::Any => RuleMatchDto::Any,
        }
    }
}

impl From<RuleMatchDto> for RuleMatch {
    fn from(mode: RuleMatchDto) -> Self {
        match mode {
            RuleMatchDto::All => RuleMatch::All,
            RuleMatchDto::Any => RuleMatch::Any,
        }
    }
}

/// Who a rule belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RuleScopeDto {
    /// Personal: the member's own private accounts only.
    Personal,
    /// Bound to one shared account.
    Account,
}

/// A categorization rule.
#[derive(Debug, Serialize, ToSchema)]
pub struct RuleDto {
    #[schema(format = Uuid)]
    pub id: String,
    pub scope: RuleScopeDto,
    /// The member a personal rule belongs to.
    #[schema(format = Uuid)]
    pub owner_user_id: Option<String>,
    /// The shared account an account rule belongs to.
    #[schema(format = Uuid)]
    pub account_id: Option<String>,
    #[schema(format = Uuid)]
    pub category_id: String,
    /// Normalized words the rule matches, whole-word and accent-folded.
    pub terms: Vec<String>,
    pub match_mode: RuleMatchDto,
    pub priority: i32,
}

impl From<CategorizationRule> for RuleDto {
    fn from(rule: CategorizationRule) -> Self {
        RuleDto {
            id: rule.id.to_string(),
            scope: match rule.scope {
                RuleScope::Personal(_) => RuleScopeDto::Personal,
                RuleScope::Account(_) => RuleScopeDto::Account,
            },
            owner_user_id: rule.scope.owner().map(|id| id.to_string()),
            account_id: rule.scope.account().map(|id| id.to_string()),
            category_id: rule.category.to_string(),
            terms: rule.terms,
            match_mode: rule.match_mode.into(),
            priority: rule.priority,
        }
    }
}

/// Creates a rule from a transaction the caller sees.
#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateRuleRequest {
    /// The transaction whose label supplies the words.
    #[schema(format = Uuid)]
    pub transaction_id: String,
    #[schema(format = Uuid)]
    pub category_id: String,
    /// Selected words. Each must appear in the transaction's label; case,
    /// accents and punctuation are ignored.
    pub terms: Vec<String>,
    pub match_mode: RuleMatchDto,
    /// Higher wins; ties go to the oldest rule. 0 to 1000.
    pub priority: i32,
}

/// Changes a rule. Omitted fields stay as they are.
#[derive(Debug, Default, Deserialize, ToSchema)]
pub struct UpdateRuleRequest {
    #[serde(default)]
    #[schema(format = Uuid)]
    pub category_id: Option<String>,
    #[serde(default)]
    pub terms: Option<Vec<String>>,
    #[serde(default)]
    pub match_mode: Option<RuleMatchDto>,
    #[serde(default)]
    pub priority: Option<i32>,
}

/// A rule and the uncategorized transactions applying it would change.
#[derive(Debug, Serialize, ToSchema)]
pub struct RulePreviewDto {
    pub rule: RuleDto,
    /// Uncategorized transactions matching the rule on the caller's writable
    /// accounts, newest first.
    pub transactions: Vec<TransactionDto>,
}

/// How many transactions an apply call changed.
#[derive(Debug, Serialize, ToSchema)]
pub struct ApplyRuleResponse {
    pub updated: u64,
}

// --- Instance and session ---------------------------------------------

/// What a client needs before signing in.
#[derive(Debug, Serialize, ToSchema)]
pub struct MetaResponse {
    /// Major version of this API (the `/api/v{n}` prefix).
    pub api_version: u32,
    /// Oldest client version this server still supports.
    pub min_client_version: &'static str,
    /// Whether the first admin exists (otherwise call `POST /setup`).
    pub bootstrapped: bool,
}

/// First start: create the household and its first admin.
#[derive(Deserialize, ToSchema)]
pub struct SetupRequest {
    /// The one-time setup code the server prints in its log at startup
    /// (`XXXX-XXXX-XXXX-XXXX`; case, spaces and dashes are ignored).
    pub setup_code: String,
    pub household_name: String,
    pub name: String,
    pub email: String,
    /// At least 12 characters.
    pub password: String,
}

#[derive(Deserialize, ToSchema)]
pub struct LoginRequest {
    pub email: String,
    pub password: String,
}

/// A household member, as other members see them.
#[derive(Debug, Serialize, ToSchema)]
pub struct UserDto {
    #[schema(format = Uuid)]
    pub id: String,
    pub name: String,
    pub role: RoleDto,
}

impl From<User> for UserDto {
    fn from(user: User) -> Self {
        UserDto {
            id: user.id.to_string(),
            name: user.name,
            role: user.role.into(),
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct HouseholdDto {
    #[schema(format = Uuid)]
    pub id: String,
    pub name: String,
}

impl From<Household> for HouseholdDto {
    fn from(household: Household) -> Self {
        HouseholdDto {
            id: household.id.to_string(),
            name: household.name,
        }
    }
}

/// The signed-in member and their household.
#[derive(Debug, Serialize, ToSchema)]
pub struct MeResponse {
    pub user: UserDto,
    pub household: HouseholdDto,
    /// Whether the server runs with `SOLDE_INSECURE_COOKIES=1`: the session
    /// cookie is then sent over plain HTTP too, so clients should warn.
    /// Only signed-in callers learn this; `/meta` does not say.
    pub insecure_cookies: bool,
}

// --- Invitations ------------------------------------------------------

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateInvitationRequest {
    /// Role the new member gets.
    pub role: RoleDto,
}

/// An invitation, without its token.
#[derive(Debug, Serialize, ToSchema)]
pub struct InvitationDto {
    #[schema(format = Uuid)]
    pub id: String,
    pub role: RoleDto,
    #[schema(format = Uuid)]
    pub created_by: String,
    #[schema(format = DateTime)]
    pub created_at: String,
    #[schema(format = DateTime)]
    pub expires_at: String,
    #[schema(format = DateTime)]
    pub accepted_at: Option<String>,
    #[schema(format = Uuid)]
    pub accepted_by: Option<String>,
}

impl From<Invitation> for InvitationDto {
    fn from(invitation: Invitation) -> Self {
        InvitationDto {
            id: invitation.id.to_string(),
            role: invitation.role.into(),
            created_by: invitation.created_by.to_string(),
            created_at: timestamp(invitation.created_at),
            expires_at: timestamp(invitation.expires_at),
            accepted_at: invitation.accepted_at.map(timestamp),
            accepted_by: invitation.accepted_by.map(|id| id.to_string()),
        }
    }
}

/// A new invitation and its token. The token is shown only here: pass it
/// on to the invitee, it cannot be read again.
#[derive(Serialize, ToSchema)]
pub struct CreatedInvitationResponse {
    pub invitation: InvitationDto,
    pub token: String,
}

/// Join the household with an invitation token.
#[derive(Deserialize, ToSchema)]
pub struct AcceptInvitationRequest {
    pub token: String,
    pub name: String,
    pub email: String,
    /// At least 12 characters.
    pub password: String,
}

// --- Accounts and sharing ---------------------------------------------

/// A manual account to create; the caller becomes its owner.
#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateAccountRequest {
    pub kind: AccountKindDto,
    pub name: String,
    #[serde(default)]
    pub iban: Option<String>,
    /// ISO 4217 code (`EUR`).
    pub currency: String,
    /// Opening balance in minor units of `currency` (see
    /// `AccountDto.minor_digits`), if known; within ±(2^53 − 1).
    #[serde(default)]
    pub balance_minor: Option<i64>,
}

/// Changes to a manual account. Omitted fields stay as they are; the IBAN,
/// currency and kind cannot change (unknown fields answer `invalid_body`).
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateAccountRequest {
    /// New name; omitted keeps it. An account always has a name, so `null`
    /// answers `invalid_body`.
    #[serde(default, deserialize_with = "not_null")]
    #[schema(value_type = String, required = false)]
    pub name: Option<String>,
    /// New opening balance in minor units of the account's currency, within
    /// ±(2^53 − 1); `null` clears it (balance unknown), omitted keeps it.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<i64>, nullable)]
    pub balance_minor: Option<Option<i64>>,
}

/// A field that may be omitted (`None`, through `#[serde(default)]`) but
/// never sent as `null`.
fn not_null<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

/// Tells a field sent as `null` (`Some(None)`) from an omitted one (`None`,
/// through `#[serde(default)]`).
fn present<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

/// An account as the caller sees it.
#[derive(Debug, Serialize, ToSchema)]
pub struct AccountDto {
    #[schema(format = Uuid)]
    pub id: String,
    pub kind: AccountKindDto,
    pub name: String,
    pub iban: Option<String>,
    pub currency: String,
    /// Decimal places of `currency` per ISO 4217 (2 for EUR and HUF, 0 for
    /// JPY, 3 for IQD). Amounts are `minor / 10^minor_digits`: use this,
    /// not a locale library, whose digits can differ (CLDR has 0 for HUF).
    pub minor_digits: u32,
    /// Opening balance in minor units, if known. It does not move with
    /// transactions: see `current_balance_minor`.
    pub balance_minor: Option<i64>,
    /// Current balance in minor units: `balance_minor` plus every booked
    /// transaction in the account's currency (pending ones are left out).
    /// `null` when the opening balance is unknown, or when the total would
    /// leave ±(2^53 − 1).
    pub current_balance_minor: Option<i64>,
    /// The caller's own permission on it.
    pub permission: PermissionDto,
}

impl From<VisibleAccount> for AccountDto {
    fn from(visible: VisibleAccount) -> Self {
        let account = visible.account;
        AccountDto {
            id: account.id.to_string(),
            kind: account.kind.into(),
            name: account.name,
            iban: account.iban,
            currency: account.currency.as_str().to_owned(),
            minor_digits: account.currency.minor_digits(),
            balance_minor: account.balance.map(|money| money.amount_minor()),
            current_balance_minor: visible.current_balance_minor,
            permission: visible.permission.into(),
        }
    }
}

/// One member's access to an account.
#[derive(Debug, Serialize, ToSchema)]
pub struct AccessDto {
    #[schema(format = Uuid)]
    pub user_id: String,
    pub permission: PermissionDto,
}

impl From<AccountAccess> for AccessDto {
    fn from(access: AccountAccess) -> Self {
        AccessDto {
            user_id: access.user_id.to_string(),
            permission: access.permission.into(),
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct GrantAccessRequest {
    pub permission: PermissionDto,
}

// --- Transactions -----------------------------------------------------

/// A transaction entered by hand.
#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateTransactionRequest {
    /// `YYYY-MM-DD`.
    #[schema(format = Date)]
    pub booking_date: String,
    /// `YYYY-MM-DD`.
    #[serde(default)]
    #[schema(format = Date)]
    pub value_date: Option<String>,
    /// Signed amount in minor units of `currency`; negative is money out.
    /// Within ±(2^53 − 1).
    pub amount_minor: i64,
    /// Must be the account's currency.
    pub currency: String,
    pub label: String,
    /// Defaults to `booked`.
    #[serde(default)]
    pub status: Option<TransactionStatusDto>,
    /// Category to assign at creation, if any. Must be a household category
    /// or one of the caller's own.
    #[serde(default)]
    #[schema(format = Uuid)]
    pub category_id: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct TransactionDto {
    #[schema(format = Uuid)]
    pub id: String,
    #[schema(format = Uuid)]
    pub account_id: String,
    #[schema(format = Date)]
    pub booking_date: String,
    #[schema(format = Date)]
    pub value_date: Option<String>,
    pub amount_minor: i64,
    pub currency: String,
    /// Decimal places of `currency` (ISO 4217), as on the account.
    pub minor_digits: u32,
    /// Bank or user text: display it, never interpret it.
    pub label: String,
    pub status: TransactionStatusDto,
    /// The category, whoever may pick it: everyone who sees the transaction
    /// sees the same one. `null` when uncategorized.
    pub category: Option<TransactionCategoryDto>,
    /// Set when this transaction is one side of an internal transfer
    /// (opposite amounts within 3 days between two household accounts): it
    /// is neither spending nor income. `null` otherwise.
    pub transfer: Option<TransferDto>,
}

/// One side of an internal transfer, as the caller may see it.
#[derive(Debug, Serialize, ToSchema)]
pub struct TransferDto {
    /// The other side, when the caller can see its account. `null` when it
    /// is on an account the caller cannot see: shown as "Internal transfer
    /// (account not visible)", and nothing else about it is revealed.
    pub counterpart: Option<TransferCounterpartDto>,
}

/// The other side of an internal transfer, on an account the caller sees.
#[derive(Debug, Serialize, ToSchema)]
pub struct TransferCounterpartDto {
    #[schema(format = Uuid)]
    pub account_id: String,
    #[schema(format = Uuid)]
    pub transaction_id: String,
}

impl From<TransferCounterpart> for TransferDto {
    fn from(counterpart: TransferCounterpart) -> Self {
        TransferDto {
            counterpart: match counterpart {
                TransferCounterpart::Visible {
                    account_id,
                    transaction_id,
                } => Some(TransferCounterpartDto {
                    account_id: account_id.to_string(),
                    transaction_id: transaction_id.to_string(),
                }),
                TransferCounterpart::Hidden => None,
            },
        }
    }
}

impl TransactionDto {
    /// Built with the transaction's category, looked up once per list.
    pub fn with_category(transaction: Transaction, category: Option<Category>) -> Self {
        TransactionDto {
            id: transaction.id.to_string(),
            account_id: transaction.account_id.to_string(),
            booking_date: transaction.booking_date.to_string(),
            value_date: transaction.value_date.map(|date| date.to_string()),
            amount_minor: transaction.amount.amount_minor(),
            currency: transaction.amount.currency().as_str().to_owned(),
            minor_digits: transaction.amount.currency().minor_digits(),
            label: transaction.label,
            status: transaction.status.into(),
            category: category.map(TransactionCategoryDto::from),
            transfer: None,
        }
    }

    /// Adds the transfer the transaction belongs to, if any.
    pub fn with_transfer(mut self, transfer: Option<TransferCounterpart>) -> Self {
        self.transfer = transfer.map(TransferDto::from);
        self
    }
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListTransactionsQuery {
    /// How many of the most recent transactions (1 to 1000, default 100).
    pub limit: Option<u32>,
}

/// Filters and position of the all-transactions list.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListAllTransactionsQuery {
    /// How many transactions to return (1 to 1000, default 100).
    pub limit: Option<u32>,
    /// Opaque cursor from the previous page's `next_cursor`; omit it for the
    /// first page. It must be sent with the same filters as the page that
    /// returned it.
    pub cursor: Option<String>,
    /// Only transactions in this category. A category the caller may not
    /// pick answers 404, like an unknown one; an archived category is not
    /// pickable, even though its past transactions keep showing it.
    pub category_id: Option<String>,
    /// Only transactions with no category. Cannot be combined with
    /// `category_id`.
    pub uncategorized: Option<bool>,
    /// Earliest booking date to include (`YYYY-MM-DD`, inclusive).
    pub date_from: Option<String>,
    /// Latest booking date to include (`YYYY-MM-DD`, inclusive).
    pub date_to: Option<String>,
}

/// One page of every transaction the caller may see.
#[derive(Debug, Serialize, ToSchema)]
pub struct TransactionsPageDto {
    /// Newest booking date first. Each transaction carries its account,
    /// category and internal transfer, like the account's own list.
    pub transactions: Vec<TransactionDto>,
    /// Opaque cursor for the next page; `null` on the last page.
    pub next_cursor: Option<String>,
}

// --- Monthly budgets --------------------------------------------------

/// One monthly budget and how much of it is spent.
#[derive(Debug, Serialize, ToSchema)]
pub struct BudgetDto {
    #[schema(format = Uuid)]
    pub id: String,
    pub category: TransactionCategoryDto,
    /// The budget's own currency. Spending from other currencies is never
    /// converted or added to it.
    pub currency: String,
    /// Decimal places of `currency` per ISO 4217.
    pub minor_digits: u32,
    /// Positive limit, in minor units.
    pub limit_minor: i64,
    /// Booked, categorized spending on the caller's visible accounts, in
    /// minor units and the same currency. Positive.
    pub spent_minor: i64,
    /// `limit_minor - spent_minor`: negative once the budget is exceeded.
    pub remaining_minor: i64,
    /// The month this progress is measured over. The budget itself recurs.
    pub year: i32,
    /// 1 to 12.
    pub month: u8,
}

impl From<BudgetProgress> for BudgetDto {
    fn from(progress: BudgetProgress) -> Self {
        let currency = progress.budget.currency();
        BudgetDto {
            id: progress.budget.id.to_string(),
            category: TransactionCategoryDto::from(progress.category),
            currency: currency.as_str().to_owned(),
            minor_digits: currency.minor_digits(),
            limit_minor: progress.budget.limit.amount_minor(),
            spent_minor: progress.spent.amount_minor(),
            remaining_minor: progress.budget.limit.amount_minor() - progress.spent.amount_minor(),
            year: progress.period.year(),
            month: progress.period.month(),
        }
    }
}

/// A budget with the booked expenses it counts.
#[derive(Debug, Serialize, ToSchema)]
pub struct BudgetTransactionsDto {
    pub budget: BudgetDto,
    pub transactions: Vec<TransactionDto>,
    /// Opaque cursor for the next page; `null` on the last page.
    pub next_cursor: Option<String>,
}

impl BudgetTransactionsDto {
    /// `mark` ties the cursor to this budget and month: the route computes
    /// it with [`crate::pagination::fingerprint`].
    pub fn new(detail: BudgetTransactions, mark: u64) -> Self {
        let next_cursor = detail
            .next_cursor
            .map(|cursor| crate::pagination::encode(cursor, mark));
        let category = detail.budget.category.clone();
        BudgetTransactionsDto {
            budget: BudgetDto::from(detail.budget),
            transactions: detail
                .transactions
                .into_iter()
                .map(|transaction| {
                    TransactionDto::with_category(transaction, Some(category.clone()))
                })
                .collect(),
            next_cursor,
        }
    }
}

/// A monthly budget to create for the caller.
#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateBudgetRequest {
    #[schema(format = Uuid)]
    pub category_id: String,
    /// Omitted: the reference currency (EUR).
    #[serde(default)]
    pub currency: Option<String>,
    /// Positive limit in minor units, within 2^53 - 1.
    pub limit_minor: i64,
    /// Month whose spending the response reports; the budget recurs every
    /// month. 0000 to 9999.
    pub year: i32,
    /// 1 to 12.
    pub month: u8,
}

/// A new budget limit, with the month whose spending the response reports.
#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateBudgetRequest {
    /// Positive limit in minor units, within 2^53 - 1.
    pub limit_minor: i64,
    /// Month whose spending the response reports; the budget recurs every
    /// month. 0000 to 9999.
    pub year: i32,
    /// 1 to 12.
    pub month: u8,
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListBudgetsQuery {
    /// 0000 to 9999.
    pub year: i32,
    /// 1 to 12.
    pub month: u8,
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListBudgetTransactionsQuery {
    /// 0000 to 9999.
    pub year: i32,
    /// 1 to 12.
    pub month: u8,
    /// Opaque cursor from the previous page's `next_cursor`; omit it for the
    /// first page. It must be sent with the same budget and month.
    pub cursor: Option<String>,
    /// 1 to 1000, default 100.
    pub limit: Option<u32>,
}

// --- API tokens -------------------------------------------------------

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateApiTokenRequest {
    /// Label to recognize the token (`"Laptop"`).
    pub name: String,
    /// Lifetime in days (1 to 3650); omit for a token that does not expire.
    #[serde(default)]
    pub expires_in_days: Option<u32>,
}

/// An API token, without its secret.
#[derive(Debug, Serialize, ToSchema)]
pub struct ApiTokenDto {
    #[schema(format = Uuid)]
    pub id: String,
    pub name: String,
    #[schema(format = DateTime)]
    pub created_at: String,
    #[schema(format = DateTime)]
    pub expires_at: Option<String>,
    #[schema(format = DateTime)]
    pub last_used_at: Option<String>,
}

impl From<ApiToken> for ApiTokenDto {
    fn from(token: ApiToken) -> Self {
        ApiTokenDto {
            id: token.id.to_string(),
            name: token.name,
            created_at: timestamp(token.created_at),
            expires_at: token.expires_at.map(timestamp),
            last_used_at: token.last_used_at.map(timestamp),
        }
    }
}

/// A new API token and its secret. The secret is shown only here: send it
/// as `Authorization: Bearer <secret>`.
#[derive(Serialize, ToSchema)]
pub struct CreatedApiTokenResponse {
    pub token: ApiTokenDto,
    pub secret: String,
}
