// SPDX-License-Identifier: AGPL-3.0-or-later
//! Storage-side records: inputs for inserts and the rows that have no domain
//! type (sessions, tokens, invitations). Accounts, users, households and
//! transactions come back as `core-domain` types.
//!
//! Token values never reach the store: callers hash them first and only the
//! hash is stored and looked up. Records carrying a password hash or a token
//! hash do not implement `Debug`, so they cannot end up in logs by accident.

use chrono::{DateTime, Utc};
use solde_core_domain::{
    AccountClaimId, AccountId, AccountKind, BankApplicationId, CategoryColor, CategoryId,
    CategoryKind, CategoryScope, ClaimStatus, Currency, CustomColor, Date, HouseholdId, Money,
    Role, RuleMatch, RuleScope, SourceState, SyncJobId, SyncJobStatus, SyncSourceKind,
    SyncTriggerKind, TransactionId, TransactionStatus, User, UserId,
};

/// A UTC instant, as stored in `TIMESTAMPTZ` (Postgres) or fixed-width text
/// (SQLite). The store keeps microsecond precision on both backends.
pub type Timestamp = DateTime<Utc>;

/// Identifies a [`Session`].
pub type SessionId = uuid::Uuid;
/// Identifies an [`ApiToken`].
pub type ApiTokenId = uuid::Uuid;
/// Identifies an [`Invitation`].
pub type InvitationId = uuid::Uuid;

/// A member to create. `email` must already be normalized by the caller
/// (trimmed, lower-cased): the store compares it byte for byte.
pub struct NewUser {
    pub household_id: HouseholdId,
    pub name: String,
    pub email: String,
    pub role: Role,
    /// PHC string from the password hasher, never the password.
    pub password_hash: String,
}

/// A member's login data, for password verification only.
pub struct UserCredentials {
    pub user: User,
    /// PHC string from the password hasher.
    pub password_hash: String,
}

/// What a new member provides: when accepting an invitation (household and
/// role come from the invitation) or at bootstrap (the first member is an
/// admin of the new household).
pub struct NewMember {
    pub name: String,
    /// Normalized by the caller, as in [`NewUser`].
    pub email: String,
    pub password_hash: String,
}

/// A browser session to open.
pub struct NewSession {
    pub user_id: UserId,
    /// Hash of the session token (the token itself is never stored).
    pub token_hash: String,
    pub expires_at: Timestamp,
}

/// An open browser session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    pub id: SessionId,
    pub user_id: UserId,
    pub created_at: Timestamp,
    pub expires_at: Timestamp,
}

/// A bearer token to create.
pub struct NewApiToken {
    pub user_id: UserId,
    /// Label chosen by the member (`"Laptop"`).
    pub name: String,
    /// Hash of the token (the token itself is never stored).
    pub token_hash: String,
    /// `None` for a token that does not expire.
    pub expires_at: Option<Timestamp>,
}

/// A bearer token, without its hash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiToken {
    pub id: ApiTokenId,
    pub user_id: UserId,
    pub name: String,
    pub created_at: Timestamp,
    pub expires_at: Option<Timestamp>,
    pub last_used_at: Option<Timestamp>,
}

/// An invitation to create.
pub struct NewInvitation {
    pub household_id: HouseholdId,
    /// Role the new member gets.
    pub role: Role,
    /// Hash of the invitation token (the token itself is never stored).
    pub token_hash: String,
    /// The admin who invited.
    pub created_by: UserId,
    pub expires_at: Timestamp,
}

/// An invitation, without its hash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invitation {
    pub id: InvitationId,
    pub household_id: HouseholdId,
    pub role: Role,
    pub created_by: UserId,
    pub created_at: Timestamp,
    pub expires_at: Timestamp,
    pub accepted_at: Option<Timestamp>,
    pub accepted_by: Option<UserId>,
}

/// A manual account to create. The creator becomes its owner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewAccount {
    pub household_id: HouseholdId,
    pub kind: AccountKind,
    pub name: String,
    /// IBAN as typed; blank counts as none. Not unique in the store (see
    /// [`Store::create_account`](crate::Store::create_account)).
    pub iban: Option<String>,
    pub currency: Currency,
    /// Opening balance in minor units of `currency`, if known.
    pub balance_minor: Option<i64>,
}

/// Changes to an account's details. `None` leaves a field as it is.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AccountChanges {
    /// New name, already cleaned by the caller.
    pub name: Option<String>,
    /// New opening balance in minor units of the account's currency:
    /// `Some(None)` clears it (balance unknown).
    pub balance_minor: Option<Option<i64>>,
}

/// A manual transaction to record. Its currency is the amount's currency.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewTransaction {
    pub account_id: solde_core_domain::AccountId,
    pub booking_date: Date,
    pub value_date: Option<Date>,
    pub amount: Money,
    pub label: String,
    pub status: TransactionStatus,
    /// Category to assign at the same time, if any. The caller checks that
    /// the actor may choose it.
    pub category: Option<CategoryId>,
}

// --- Categories -------------------------------------------------------

/// A category to create.
///
/// The store only persists what it is given: `services` decides who may
/// create which scope, rename or promote a category.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewCategory {
    pub household_id: HouseholdId,
    pub scope: CategoryScope,
    /// Stable key of a default category; `None` for custom ones.
    pub key: Option<String>,
    pub name: String,
    pub kind: CategoryKind,
    pub color: CategoryColor,
    /// A free colour overriding the palette token, when the member picked one.
    pub custom_color: Option<CustomColor>,
}

/// Changes to a category. `None` leaves a field as it is.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CategoryChanges {
    /// New label, already cleaned by the caller.
    pub name: Option<String>,
    pub kind: Option<CategoryKind>,
    pub color: Option<CategoryColor>,
    /// `Some(Some(c))` sets a custom colour, `Some(None)` clears it back to
    /// the palette token.
    pub custom_color: Option<Option<CustomColor>>,
}

// --- Monthly budgets --------------------------------------------------

/// A monthly budget to create. `services` checks the member may pick the
/// category; the store checks that member and category share a household.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewBudget {
    pub user_id: UserId,
    pub category_id: CategoryId,
    /// The budget's own currency. Transactions in another currency never
    /// count towards it.
    pub currency: Currency,
    /// Positive limit, in minor units of `currency`.
    pub limit_minor: i64,
}

// --- Categorization rules ---------------------------------------------

/// A categorization rule to create. `terms` are already normalized single
/// words; `services` validates them against a real transaction label.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewCategorizationRule {
    pub household_id: HouseholdId,
    pub scope: RuleScope,
    pub category: CategoryId,
    pub terms: Vec<String>,
    pub match_mode: RuleMatch,
    pub priority: i32,
}

/// Changes to a rule. `None` leaves a field as it is.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RuleChanges {
    pub category: Option<CategoryId>,
    pub terms: Option<Vec<String>>,
    pub match_mode: Option<RuleMatch>,
    pub priority: Option<i32>,
}

// --- Bank connections and their account sources ----------------------

/// A bank connection to create. The owner is the only member who may
/// complete its 2FA.
pub struct NewConnection {
    pub household_id: HouseholdId,
    pub owner_user_id: UserId,
    /// Connector manifest id (`"fake-bank"`, ...).
    pub connector_id: String,
    /// Opaque ciphertext of the connector's credentials (vault envelope).
    pub sealed_credentials: String,
    /// Opaque ciphertext of the saved bank session, if any.
    pub sealed_session: Option<String>,
}

/// The sealed blobs of one connection. No `Debug`: ciphertext only, but it
/// must never reach a log by accident.
pub struct ConnectionSecrets {
    pub sealed_credentials: String,
    pub sealed_session: Option<String>,
    /// The re-login secret (ADR-0005), sealed under its own domain; `None`
    /// while the owner has not opted in.
    pub sealed_relogin: Option<String>,
}

/// A bank application to create: one set of application credentials an owner
/// reuses across several connections (for example one Enable Banking
/// application). `sealed_credentials` is the vault envelope of the
/// application-only fields (no bank/ASPSP choice).
pub struct NewBankApplication {
    pub household_id: HouseholdId,
    pub owner_user_id: UserId,
    /// Connector manifest id the application belongs to.
    pub connector_id: String,
    /// Label chosen by the owner, to tell applications apart in the UI.
    pub name: String,
    pub sealed_credentials: String,
}

/// One bank application, minus its secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BankApplication {
    pub id: BankApplicationId,
    pub household_id: HouseholdId,
    pub owner_user_id: UserId,
    pub connector_id: String,
    pub name: String,
    pub created_at: Timestamp,
}

/// The sealed credentials of one bank application. No `Debug`: ciphertext
/// only, but it must never reach a log by accident.
pub struct BankApplicationSecrets {
    pub sealed_credentials: String,
}

/// The source choice of one bank connection (ADR-0001), as stored.
///
/// The sync engine reads it into its source state machine; only an explicit
/// user action changes `source`, and only a sync outcome changes
/// `direct_broken_since`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ConnectionSourceState {
    /// The source the user chose.
    pub source: SyncSourceKind,
    /// Since when the direct connector reports itself broken, if it does.
    pub direct_broken_since: Option<Timestamp>,
    /// The owner dismissed the switch proposal of the current breakage.
    pub proposal_dismissed: bool,
}

/// One connection feeding one account. `(connection_id, remote_account_id)`
/// identifies it, so syncing the same bank account twice updates one row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewAccountSource {
    pub account_id: solde_core_domain::AccountId,
    pub connection_id: solde_core_domain::ConnectionId,
    /// The bank's own account id, unique within the connection.
    pub remote_account_id: String,
    /// Whether this source wins on conflicts.
    pub authoritative: bool,
    pub state: SourceState,
}

// --- Sync jobs --------------------------------------------------------

/// A sync job, as stored. No credentials: it only records how the sync was
/// started and where it stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncJob {
    pub id: SyncJobId,
    pub connection_id: solde_core_domain::ConnectionId,
    pub household_id: HouseholdId,
    /// The member whose action started it, if any (scheduled jobs have none).
    pub requested_by: Option<UserId>,
    pub trigger: SyncTriggerKind,
    pub status: SyncJobStatus,
    /// How many times a worker claimed it.
    pub attempts: u32,
    /// When the current claim expires (only while `running`).
    pub lease_expires_at: Option<Timestamp>,
    /// When a queued job becomes claimable (only after a retry).
    pub next_attempt_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub finished_at: Option<Timestamp>,
    /// The write-ahead marker of an unattended re-login's password submit
    /// (ADR-0005 § 2), if the job ever sent one.
    pub relogin: Option<ReloginMarker>,
}

/// How far a job's one unattended password submit went. Never reset: once
/// set, the job never sends the password again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReloginMarker {
    /// Committed before the submit left; the bank's answer is unknown.
    Sent,
    /// The bank's answer was recognised as a success.
    Accepted,
}

/// A sync job to record. Creation is idempotent per connection: while an
/// active job exists, the store returns it instead of creating another.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewSyncJob {
    pub connection_id: solde_core_domain::ConnectionId,
    pub household_id: HouseholdId,
    pub requested_by: Option<UserId>,
    pub trigger: SyncTriggerKind,
}

/// A worker's claim on a job: the token proves the claim is current, so a
/// worker whose lease expired can no longer renew or finish it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncJobLease {
    pub job: SyncJob,
    /// Opaque worker id (never a secret).
    pub worker: String,
    /// Monotonic fence, incremented on every claim.
    pub token: u64,
}

/// How a claimed job ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncJobOutcome {
    /// Committed everything it fetched.
    Succeeded,
    /// Permanent failure: the job is over.
    Failed,
    /// Needs the connection owner: the job stays active, without a lease.
    NeedsUserAction,
    /// Transient failure: the job is queued again for `at`.
    Retry { at: Timestamp },
}

/// One connection's schedule (v1: a fixed interval, no cron).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyncSchedule {
    pub connection_id: solde_core_domain::ConnectionId,
    pub interval_seconds: u32,
    pub next_run_at: Timestamp,
    pub enabled: bool,
}

// --- Ingestion --------------------------------------------------------

/// A detected internal transfer, with the account of each side. Read it
/// through `services`, which hides the side a member cannot see.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransferLink {
    pub outflow: TransactionId,
    pub outflow_account: AccountId,
    pub inflow: TransactionId,
    pub inflow_account: AccountId,
}

/// One transaction as a connector reported it, ready to be ingested.
///
/// Booked transactions carry the bank's id and the SDK's occurrence index,
/// which together identify them within the account. Pending transactions the
/// bank gives no id keep both empty and are replaced as a set on each sync.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncomingTransaction {
    pub remote_id: Option<String>,
    pub occurrence_index: Option<u32>,
    pub booking_date: Date,
    pub value_date: Option<Date>,
    pub amount: Money,
    pub label: String,
    pub status: TransactionStatus,
}

// --- Positions and quotes ---------------------------------------------

/// One holding of an account's current snapshot, ready for a replace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncomingPosition {
    pub isin: Option<String>,
    /// Untrusted bank text.
    pub name: String,
    /// Exact decimal quantity, as text (`"12.5"`): never a float.
    pub quantity: String,
    /// Exact decimal price of one unit, as text.
    pub unit_price: Option<String>,
    /// Exact decimal average cost of one unit, as text.
    pub unit_cost: Option<String>,
    pub market_value_minor: Option<i64>,
    pub currency: Currency,
}

/// A stored holding, with the instant of its snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Position {
    pub isin: Option<String>,
    /// Untrusted bank text.
    pub name: String,
    pub quantity: String,
    pub unit_price: Option<String>,
    pub unit_cost: Option<String>,
    pub market_value_minor: Option<i64>,
    pub currency: Currency,
    pub observed_at: Timestamp,
}

/// A price snapshot for one instrument, keyed on its ISIN.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncomingQuote {
    pub isin: String,
    /// Exact decimal price of one unit, as text.
    pub price: String,
    pub currency: Currency,
    /// When the bank observed it; the sync time stands in when `None`.
    pub quoted_at: Option<Timestamp>,
}

/// A stored quote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Quote {
    pub isin: String,
    pub price: String,
    pub currency: Currency,
    pub quoted_at: Timestamp,
}

// --- Account claims ---------------------------------------------------

/// A pending claim to record. The store normalizes `iban`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewAccountClaim {
    pub household_id: HouseholdId,
    pub iban: String,
    pub requester_user_id: UserId,
    /// The private account the IBAN matched, when already known.
    pub target_account_id: Option<AccountId>,
}

/// One member's claim on an account another member owns.
///
/// Its `iban` is normalized. The target is cleared (`None`) when the account
/// is deleted; a refusal still stands, a pending or accepted claim becomes
/// [`Cancelled`](ClaimStatus::Cancelled).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountClaim {
    pub id: AccountClaimId,
    pub household_id: HouseholdId,
    pub iban: String,
    pub requester_user_id: UserId,
    pub target_account_id: Option<AccountId>,
    pub status: ClaimStatus,
    pub created_at: Timestamp,
    pub decided_at: Option<Timestamp>,
}

/// What recording a claim and its source did, atomically.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaimDisposition {
    /// The claim waits for the account's owner: the source is quarantined.
    Pending,
    /// The claim was already accepted: the source feeds the account.
    Active,
    /// The claim was refused: nothing was written.
    Refused,
}
