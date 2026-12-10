// SPDX-License-Identifier: AGPL-3.0-or-later
//! [`SqlStore`]: the one [`Store`] implementation, generic over the SQLx
//! database (decision A1). Every statement here runs unchanged on
//! PostgreSQL and SQLite; what differs lives in [`crate::overrides`].
//!
//! There is no compile-time query checking (`query!` needs one concrete
//! database), so the contract tests in `tests/contract.rs` exercise every
//! method on both backends.

use std::collections::{BTreeSet, HashMap};

use async_trait::async_trait;
use chrono::{NaiveDate, Utc};
use solde_core_domain::{
    Account, AccountAccess, AccountClaimId, AccountId, AccountKind, AccountSource, Action,
    BankApplicationId, Budget, BudgetId, CategorizationRule, Category, CategoryId, CategoryKind,
    CategoryScope, CategorySource, ClaimStatus, Connection, ConnectionId, Currency, CustomColor,
    Date, Household, HouseholdId, Money, Permission, Role, RuleId, RuleScope, SourceState,
    SyncJobId, SyncJobStatus, SyncSourceKind, SyncTriggerKind, Transaction, TransactionId,
    TransactionStatus, TransferCandidate, User, UserId, normalize_iban, pair_transfers,
    permission_on, select_rule,
};
use sqlx::{ColumnIndex, Executor, IntoArguments, Pool, Row};

use crate::StoreError;
use crate::codec::{
    category_color_from_text, category_kind_from_text, category_source_from_text,
    category_source_to_text, claim_status_from_text, claim_status_to_text, date_from_db,
    date_to_db, job_status_from_text, job_status_to_text, permission_from_text, permission_to_text,
    relogin_marker_from_text, relogin_marker_to_text, role_from_text, role_to_text,
    rule_match_from_text, source_state_from_text, source_state_to_text, status_from_text,
    status_to_text, sync_source_from_text, sync_source_to_text, terms_from_text, terms_to_text,
    trigger_kind_from_text, trigger_kind_to_text,
};
use crate::migrate::SCHEMA_VERSION;
use crate::model::{
    AccountChanges, AccountClaim, ApiToken, ApiTokenId, BankApplication, BankApplicationSecrets,
    CategoryChanges, ClaimDisposition, ConnectionSecrets, ConnectionSourceState, IncomingPosition,
    IncomingQuote, IncomingTransaction, Invitation, InvitationId, NewAccount, NewAccountClaim,
    NewAccountSource, NewApiToken, NewBankApplication, NewBudget, NewCategorizationRule,
    NewCategory, NewConnection, NewInvitation, NewMember, NewSession, NewSyncJob, NewTransaction,
    NewUser, Position, Quote, ReloginMarker, RuleChanges, Session, SyncJob, SyncJobLease,
    SyncJobOutcome, SyncSchedule, Timestamp, TransferLink, UserCredentials,
};
use crate::overrides::{Dialect, truncate};
use crate::store::{
    Backend, BudgetTransactionsQuery, Store, TransactionCategoryFilter, TransactionCursor,
    TransactionListFilters,
};

/// The schema version that introduced `transfer_links`.
const TRANSFER_LINKS_VERSION: i64 = 10;

/// The SQLx-backed [`Store`], for [`sqlx::Postgres`] or [`sqlx::Sqlite`].
///
/// Reads go to `reader`, writes to `writer`. On PostgreSQL both are the same
/// pool; on a SQLite file the writer has a single connection (SQLite allows
/// one writer at a time) and the readers are read-only.
pub struct SqlStore<DB: sqlx::Database> {
    reader: Pool<DB>,
    writer: Pool<DB>,
}

impl<DB: sqlx::Database> Clone for SqlStore<DB> {
    fn clone(&self) -> Self {
        Self {
            reader: self.reader.clone(),
            writer: self.writer.clone(),
        }
    }
}

impl<DB: sqlx::Database> SqlStore<DB> {
    pub(crate) fn from_pools(reader: Pool<DB>, writer: Pool<DB>) -> Self {
        Self { reader, writer }
    }

    /// Closes every connection. Pending queries finish first.
    pub async fn close(&self) {
        self.reader.close().await;
        self.writer.close().await;
    }
}

// Column lists shared by several statements, as macros so `concat!` can
// build each statement as one `&'static str`.
macro_rules! user_columns {
    () => {
        "id, household_id, name, role"
    };
}
macro_rules! session_columns {
    () => {
        "id, user_id, created_at, expires_at"
    };
}
macro_rules! api_token_columns {
    () => {
        "id, user_id, name, created_at, expires_at, last_used_at"
    };
}
macro_rules! invitation_columns {
    () => {
        "id, household_id, role, created_by, created_at, expires_at, accepted_at, accepted_by"
    };
}
macro_rules! account_columns {
    () => {
        "id, household_id, kind, name, iban, currency, balance_minor"
    };
}
macro_rules! transaction_columns {
    () => {
        "id, account_id, booking_date, value_date, amount_minor, currency, label, status, \
         remote_id, occurrence_index, category_id, category_source"
    };
}
/// The same columns, qualified for a join where `budgets` shares names.
macro_rules! joined_transaction_columns {
    () => {
        "t.id AS id, t.account_id AS account_id, t.booking_date AS booking_date, \
         t.value_date AS value_date, t.amount_minor AS amount_minor, \
         t.currency AS currency, t.label AS label, t.status AS status, \
         t.remote_id AS remote_id, t.occurrence_index AS occurrence_index, \
         t.category_id AS category_id, t.category_source AS category_source"
    };
}
macro_rules! connection_columns {
    () => {
        "id, household_id, owner_user_id, connector_id"
    };
}
macro_rules! category_columns {
    () => {
        "id, household_id, owner_user_id, key, name, kind, color, custom_color, archived_at"
    };
}
macro_rules! rule_columns {
    () => {
        "id, household_id, owner_user_id, account_id, category_id, terms, match_mode, \
         CAST(priority AS BIGINT) AS priority"
    };
}
macro_rules! budget_columns {
    () => {
        "id, user_id, category_id, currency, limit_minor"
    };
}
macro_rules! bank_application_columns {
    () => {
        "id, household_id, owner_user_id, connector_id, name, created_at"
    };
}
macro_rules! account_source_columns {
    () => {
        "id, account_id, connection_id, authoritative, state"
    };
}
macro_rules! account_claim_columns {
    () => {
        "id, household_id, iban, requester_user_id, target_account_id, status, created_at, decided_at"
    };
}
/// `SELECT <columns> <rest>` as one `&'static str`.
macro_rules! select {
    ($columns:ident, $rest:literal) => {
        concat!("SELECT ", $columns!(), " ", $rest)
    };
}
macro_rules! sync_job_columns {
    () => {
        "id, connection_id, household_id, requested_by, trigger_kind, status, attempts, \
         lease_expires_at, next_attempt_at, created_at, finished_at, relogin_marker"
    };
}
macro_rules! sync_schedule_columns {
    () => {
        "connection_id, interval_seconds, next_run_at, enabled"
    };
}
/// The connection's active job: at most one, by the partial unique index.
macro_rules! active_job_select {
    () => {
        concat!(
            "SELECT ",
            sync_job_columns!(),
            " FROM sync_jobs WHERE connection_id = $1 AND status IN ",
            "('queued', 'running', 'needs_user_action')",
            " ORDER BY created_at DESC, id DESC LIMIT 1"
        )
    };
}
/// The oldest job a worker may claim: queued and due, or running with an
/// expired lease.
macro_rules! claimable_job_select {
    () => {
        concat!(
            "SELECT ",
            sync_job_columns!(),
            " FROM sync_jobs WHERE (status = 'queued' AND (next_attempt_at IS NULL",
            " OR next_attempt_at <= $1)) OR (status = 'running'",
            " AND lease_expires_at IS NOT NULL AND lease_expires_at <= $1)",
            " ORDER BY COALESCE(next_attempt_at, created_at), created_at LIMIT 1"
        )
    };
}

/// A new UUIDv7 (time-ordered, so ids sort roughly by creation).
fn new_id() -> u128 {
    uuid::Uuid::now_v7().as_u128()
}

fn now() -> Timestamp {
    truncate(Utc::now())
}

/// `$first, $first+1, ...` for an `IN (...)` list, in binding order.
fn placeholders(count: usize, first: usize) -> String {
    (0..count)
        .map(|index| format!("${}", first + index))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Same rule as `AccountIdentity::for_account`: a blank IBAN is no IBAN.
fn clean_iban(iban: Option<String>) -> (Option<String>, Option<String>) {
    match iban {
        Some(raw) => {
            let normalized = normalize_iban(&raw);
            if normalized.is_empty() {
                (None, None)
            } else {
                (Some(raw), Some(normalized))
            }
        }
        None => (None, None),
    }
}

// The bounds below say "this database can bind and decode the plain types
// the store uses, and its connections and pools run queries". They are
// repeated on both impl blocks because Rust does not carry where-clauses
// over from a trait definition.
impl<DB> SqlStore<DB>
where
    DB: Dialect,
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    DB::Arguments: IntoArguments<DB>,
    for<'a> &'a str: ColumnIndex<DB::Row>,
    for<'q> i64: sqlx::Encode<'q, DB> + sqlx::Type<DB>,
    for<'r> i64: sqlx::Decode<'r, DB>,
    for<'q> String: sqlx::Encode<'q, DB> + sqlx::Type<DB>,
    for<'r> String: sqlx::Decode<'r, DB>,
    for<'q> NaiveDate: sqlx::Encode<'q, DB> + sqlx::Type<DB>,
    for<'r> NaiveDate: sqlx::Decode<'r, DB>,
    for<'q> Option<i64>: sqlx::Encode<'q, DB>,
    for<'q> Option<String>: sqlx::Encode<'q, DB>,
    for<'q> Option<NaiveDate>: sqlx::Encode<'q, DB>,
    for<'q> Option<DB::Timestamp>: sqlx::Encode<'q, DB>,
    for<'q> Option<DB::Id>: sqlx::Encode<'q, DB>,
{
    /// Starts a write transaction that must not interleave with another
    /// process (migrations, bootstrap, access changes, account deletion,
    /// manual transactions, account creation with an IBAN): it holds the
    /// write lock before its first read, so it never acts on a stale
    /// snapshot.
    async fn begin_exclusive(&self) -> Result<sqlx::Transaction<'static, DB>, StoreError> {
        let mut tx = match DB::BEGIN_EXCLUSIVE {
            Some(statement) => self.writer.begin_with(statement).await?,
            None => self.writer.begin().await?,
        };
        if let Some(lock) = DB::WRITE_LOCK {
            sqlx::query(lock).execute(&mut *tx).await?;
        }
        Ok(tx)
    }

    /// Applies every migration newer than the database, in one transaction.
    /// [`StoreError::SchemaTooNew`] (and no change at all) when the
    /// database is already ahead of this binary.
    pub async fn migrate(&self) -> Result<(), StoreError> {
        let mut tx = self.begin_exclusive().await?;
        let exists: i64 = sqlx::query(DB::SCHEMA_META_EXISTS)
            .fetch_one(&mut *tx)
            .await?
            .try_get("n")?;
        let current: i64 = if exists > 0 {
            sqlx::query("SELECT COALESCE(MAX(version), 0) AS v FROM schema_meta")
                .fetch_one(&mut *tx)
                .await?
                .try_get("v")?
        } else {
            0
        };
        if current > SCHEMA_VERSION {
            return Err(StoreError::SchemaTooNew {
                database: current,
                binary: SCHEMA_VERSION,
            });
        }
        for migration in DB::MIGRATIONS.iter().filter(|m| m.version > current) {
            sqlx::raw_sql(migration.sql).execute(&mut *tx).await?;
            sqlx::query("INSERT INTO schema_meta (version, name, applied_at) VALUES ($1, $2, $3)")
                .bind(migration.version)
                .bind(migration.name.to_owned())
                .bind(DB::timestamp(now()))
                .execute(&mut *tx)
                .await?;
        }
        // Version 10 adds internal transfers: pair what is already there, so
        // an upgrade does not wait for the next sync to show them.
        if current < TRANSFER_LINKS_VERSION {
            let households: Vec<HouseholdId> = sqlx::query("SELECT id FROM households ORDER BY id")
                .fetch_all(&mut *tx)
                .await?
                .iter()
                .map(|row| Ok(HouseholdId::from_u128(Self::get_id(row, "id")?)))
                .collect::<Result<_, StoreError>>()?;
            for household_id in households {
                Self::link_transfers(&mut tx, household_id).await?;
            }
        }
        tx.commit().await?;
        Ok(())
    }

    fn id(raw: u128) -> DB::Id {
        DB::id(raw)
    }

    fn get_id(row: &DB::Row, column: &str) -> Result<u128, StoreError> {
        Ok(DB::id_value(row.try_get::<DB::Id, _>(column)?))
    }

    fn get_opt_id(row: &DB::Row, column: &str) -> Result<Option<u128>, StoreError> {
        Ok(row.try_get::<Option<DB::Id>, _>(column)?.map(DB::id_value))
    }

    fn ts(ts: Timestamp) -> DB::Timestamp {
        DB::timestamp(truncate(ts))
    }

    fn get_ts(row: &DB::Row, column: &str) -> Result<Timestamp, StoreError> {
        DB::timestamp_value(row.try_get::<DB::Timestamp, _>(column)?)
    }

    fn get_opt_ts(row: &DB::Row, column: &str) -> Result<Option<Timestamp>, StoreError> {
        row.try_get::<Option<DB::Timestamp>, _>(column)?
            .map(DB::timestamp_value)
            .transpose()
    }

    fn decode_household(row: &DB::Row) -> Result<Household, StoreError> {
        Ok(Household {
            id: HouseholdId::from_u128(Self::get_id(row, "id")?),
            name: row.try_get("name")?,
        })
    }

    fn decode_user(row: &DB::Row) -> Result<User, StoreError> {
        Ok(User {
            id: UserId::from_u128(Self::get_id(row, "id")?),
            household_id: HouseholdId::from_u128(Self::get_id(row, "household_id")?),
            name: row.try_get("name")?,
            role: role_from_text(&row.try_get::<String, _>("role")?)?,
        })
    }

    fn decode_session(row: &DB::Row) -> Result<Session, StoreError> {
        Ok(Session {
            id: uuid::Uuid::from_u128(Self::get_id(row, "id")?),
            user_id: UserId::from_u128(Self::get_id(row, "user_id")?),
            created_at: Self::get_ts(row, "created_at")?,
            expires_at: Self::get_ts(row, "expires_at")?,
        })
    }

    fn decode_api_token(row: &DB::Row) -> Result<ApiToken, StoreError> {
        Ok(ApiToken {
            id: uuid::Uuid::from_u128(Self::get_id(row, "id")?),
            user_id: UserId::from_u128(Self::get_id(row, "user_id")?),
            name: row.try_get("name")?,
            created_at: Self::get_ts(row, "created_at")?,
            expires_at: Self::get_opt_ts(row, "expires_at")?,
            last_used_at: Self::get_opt_ts(row, "last_used_at")?,
        })
    }

    fn decode_invitation(row: &DB::Row) -> Result<Invitation, StoreError> {
        Ok(Invitation {
            id: uuid::Uuid::from_u128(Self::get_id(row, "id")?),
            household_id: HouseholdId::from_u128(Self::get_id(row, "household_id")?),
            role: role_from_text(&row.try_get::<String, _>("role")?)?,
            created_by: UserId::from_u128(Self::get_id(row, "created_by")?),
            created_at: Self::get_ts(row, "created_at")?,
            expires_at: Self::get_ts(row, "expires_at")?,
            accepted_at: Self::get_opt_ts(row, "accepted_at")?,
            accepted_by: Self::get_opt_id(row, "accepted_by")?.map(UserId::from_u128),
        })
    }

    fn decode_account(row: &DB::Row) -> Result<Account, StoreError> {
        let currency = Currency::new(&row.try_get::<String, _>("currency")?)
            .map_err(|_| StoreError::Corrupt("currency"))?;
        let kind: AccountKind = row
            .try_get::<String, _>("kind")?
            .parse()
            .map_err(|_| StoreError::Corrupt("account kind"))?;
        Ok(Account {
            id: AccountId::from_u128(Self::get_id(row, "id")?),
            household_id: HouseholdId::from_u128(Self::get_id(row, "household_id")?),
            kind,
            name: row.try_get("name")?,
            iban: row.try_get("iban")?,
            currency,
            balance: row
                .try_get::<Option<i64>, _>("balance_minor")?
                .map(|minor| Money::from_minor(minor, currency)),
        })
    }

    fn decode_access(row: &DB::Row) -> Result<AccountAccess, StoreError> {
        Ok(AccountAccess {
            account_id: AccountId::from_u128(Self::get_id(row, "account_id")?),
            user_id: UserId::from_u128(Self::get_id(row, "user_id")?),
            permission: permission_from_text(&row.try_get::<String, _>("permission")?)?,
        })
    }

    fn decode_transaction(row: &DB::Row) -> Result<Transaction, StoreError> {
        let currency = Currency::new(&row.try_get::<String, _>("currency")?)
            .map_err(|_| StoreError::Corrupt("currency"))?;
        let occurrence_index = row
            .try_get::<Option<i64>, _>("occurrence_index")?
            .map(|index| u32::try_from(index).map_err(|_| StoreError::Corrupt("occurrence index")))
            .transpose()?;
        Ok(Transaction {
            id: TransactionId::from_u128(Self::get_id(row, "id")?),
            account_id: AccountId::from_u128(Self::get_id(row, "account_id")?),
            booking_date: date_from_db(row.try_get("booking_date")?)?,
            value_date: row
                .try_get::<Option<NaiveDate>, _>("value_date")?
                .map(date_from_db)
                .transpose()?,
            amount: Money::from_minor(row.try_get("amount_minor")?, currency),
            label: row.try_get("label")?,
            status: status_from_text(&row.try_get::<String, _>("status")?)?,
            remote_id: row.try_get("remote_id")?,
            occurrence_index,
            category: Self::get_opt_id(row, "category_id")?.map(CategoryId::from_u128),
            category_source: category_source_from_text(
                &row.try_get::<String, _>("category_source")?,
            )?,
        })
    }

    fn decode_connection(row: &DB::Row) -> Result<Connection, StoreError> {
        Ok(Connection {
            id: ConnectionId::from_u128(Self::get_id(row, "id")?),
            household_id: HouseholdId::from_u128(Self::get_id(row, "household_id")?),
            owner_user_id: UserId::from_u128(Self::get_id(row, "owner_user_id")?),
            connector_id: row.try_get("connector_id")?,
        })
    }

    fn decode_category(row: &DB::Row) -> Result<Category, StoreError> {
        let owner = Self::get_opt_id(row, "owner_user_id")?;
        Ok(Category {
            id: CategoryId::from_u128(Self::get_id(row, "id")?),
            household_id: HouseholdId::from_u128(Self::get_id(row, "household_id")?),
            scope: match owner {
                Some(owner) => CategoryScope::Personal(UserId::from_u128(owner)),
                None => CategoryScope::Household,
            },
            key: row.try_get("key")?,
            name: row.try_get("name")?,
            kind: category_kind_from_text(&row.try_get::<String, _>("kind")?)?,
            color: category_color_from_text(&row.try_get::<String, _>("color")?)?,
            custom_color: row
                .try_get::<Option<String>, _>("custom_color")?
                .map(|text| CustomColor::parse(&text))
                .transpose()
                .map_err(|_| StoreError::Corrupt("custom colour"))?,
            archived: Self::get_opt_ts(row, "archived_at")?.is_some(),
        })
    }

    fn decode_budget(row: &DB::Row) -> Result<Budget, StoreError> {
        let currency = Currency::new(&row.try_get::<String, _>("currency")?)
            .map_err(|_| StoreError::Corrupt("currency"))?;
        Budget::new(
            BudgetId::from_u128(Self::get_id(row, "id")?),
            UserId::from_u128(Self::get_id(row, "user_id")?),
            CategoryId::from_u128(Self::get_id(row, "category_id")?),
            Money::from_minor(row.try_get("limit_minor")?, currency),
        )
        .map_err(|_| StoreError::Corrupt("budget limit"))
    }

    fn decode_rule(row: &DB::Row) -> Result<CategorizationRule, StoreError> {
        let owner = Self::get_opt_id(row, "owner_user_id")?;
        let account = Self::get_opt_id(row, "account_id")?;
        let scope = match (owner, account) {
            (Some(owner), None) => RuleScope::Personal(UserId::from_u128(owner)),
            (None, Some(account)) => RuleScope::Account(AccountId::from_u128(account)),
            _ => return Err(StoreError::Corrupt("rule scope")),
        };
        Ok(CategorizationRule {
            id: RuleId::from_u128(Self::get_id(row, "id")?),
            household_id: HouseholdId::from_u128(Self::get_id(row, "household_id")?),
            scope,
            category: CategoryId::from_u128(Self::get_id(row, "category_id")?),
            terms: terms_from_text(&row.try_get::<String, _>("terms")?),
            match_mode: rule_match_from_text(&row.try_get::<String, _>("match_mode")?)?,
            priority: i32::try_from(row.try_get::<i64, _>("priority")?)
                .map_err(|_| StoreError::Corrupt("rule priority"))?,
        })
    }

    fn decode_bank_application(row: &DB::Row) -> Result<BankApplication, StoreError> {
        Ok(BankApplication {
            id: BankApplicationId::from_u128(Self::get_id(row, "id")?),
            household_id: HouseholdId::from_u128(Self::get_id(row, "household_id")?),
            owner_user_id: UserId::from_u128(Self::get_id(row, "owner_user_id")?),
            connector_id: row.try_get("connector_id")?,
            name: row.try_get("name")?,
            created_at: Self::get_ts(row, "created_at")?,
        })
    }

    fn decode_account_source(row: &DB::Row) -> Result<AccountSource, StoreError> {
        Ok(AccountSource {
            id: solde_core_domain::AccountSourceId::from_u128(Self::get_id(row, "id")?),
            account_id: AccountId::from_u128(Self::get_id(row, "account_id")?),
            connection_id: ConnectionId::from_u128(Self::get_id(row, "connection_id")?),
            authoritative: row.try_get::<i64, _>("authoritative")? != 0,
            state: source_state_from_text(&row.try_get::<String, _>("state")?)?,
        })
    }

    fn decode_account_claim(row: &DB::Row) -> Result<AccountClaim, StoreError> {
        Ok(AccountClaim {
            id: AccountClaimId::from_u128(Self::get_id(row, "id")?),
            household_id: HouseholdId::from_u128(Self::get_id(row, "household_id")?),
            iban: row.try_get("iban")?,
            requester_user_id: UserId::from_u128(Self::get_id(row, "requester_user_id")?),
            target_account_id: Self::get_opt_id(row, "target_account_id")?
                .map(AccountId::from_u128),
            status: claim_status_from_text(&row.try_get::<String, _>("status")?)?,
            created_at: Self::get_ts(row, "created_at")?,
            decided_at: Self::get_opt_ts(row, "decided_at")?,
        })
    }

    fn decode_sync_job(row: &DB::Row) -> Result<SyncJob, StoreError> {
        let attempts = u32::try_from(row.try_get::<i64, _>("attempts")?)
            .map_err(|_| StoreError::Corrupt("sync job attempts"))?;
        Ok(SyncJob {
            id: SyncJobId::from_u128(Self::get_id(row, "id")?),
            connection_id: ConnectionId::from_u128(Self::get_id(row, "connection_id")?),
            household_id: HouseholdId::from_u128(Self::get_id(row, "household_id")?),
            requested_by: Self::get_opt_id(row, "requested_by")?.map(UserId::from_u128),
            trigger: trigger_kind_from_text(&row.try_get::<String, _>("trigger_kind")?)?,
            status: job_status_from_text(&row.try_get::<String, _>("status")?)?,
            attempts,
            lease_expires_at: Self::get_opt_ts(row, "lease_expires_at")?,
            next_attempt_at: Self::get_opt_ts(row, "next_attempt_at")?,
            created_at: Self::get_ts(row, "created_at")?,
            finished_at: Self::get_opt_ts(row, "finished_at")?,
            relogin: row
                .try_get::<Option<String>, _>("relogin_marker")?
                .as_deref()
                .map(relogin_marker_from_text)
                .transpose()?,
        })
    }

    fn decode_sync_schedule(row: &DB::Row) -> Result<SyncSchedule, StoreError> {
        let interval_seconds = u32::try_from(row.try_get::<i64, _>("interval_seconds")?)
            .map_err(|_| StoreError::Corrupt("sync schedule interval"))?;
        Ok(SyncSchedule {
            connection_id: ConnectionId::from_u128(Self::get_id(row, "connection_id")?),
            interval_seconds,
            next_run_at: Self::get_ts(row, "next_run_at")?,
            enabled: row.try_get::<i64, _>("enabled")? != 0,
        })
    }

    async fn insert_user<'c, E>(executor: E, id: u128, user: NewUser) -> Result<User, StoreError>
    where
        E: Executor<'c, Database = DB>,
    {
        sqlx::query(
            "INSERT INTO users (id, household_id, name, email, role, password_hash, created_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(Self::id(id))
        .bind(Self::id(user.household_id.as_u128()))
        .bind(user.name.clone())
        .bind(user.email)
        .bind(role_to_text(user.role).to_owned())
        .bind(user.password_hash)
        .bind(Self::ts(now()))
        .execute(executor)
        .await?;
        Ok(User {
            id: UserId::from_u128(id),
            household_id: user.household_id,
            name: user.name,
            role: user.role,
        })
    }

    /// Grants (or changes) a permission, only when the member and the account
    /// belong to the same household. Returns `false` when nothing matched (an
    /// unknown account or member, or one from another household).
    async fn insert_access<'c, E>(
        executor: E,
        account_id: AccountId,
        user_id: UserId,
        permission: Permission,
    ) -> Result<bool, StoreError>
    where
        E: Executor<'c, Database = DB>,
    {
        let result = sqlx::query(
            "INSERT INTO account_access (account_id, user_id, permission) \
             SELECT a.id, u.id, $3 FROM accounts a JOIN users u ON u.household_id = a.household_id \
             WHERE a.id = $1 AND u.id = $2 \
             ON CONFLICT (account_id, user_id) DO UPDATE SET permission = excluded.permission",
        )
        .bind(DB::id(account_id.as_u128()))
        .bind(DB::id(user_id.as_u128()))
        .bind(permission_to_text(permission).to_owned())
        .execute(executor)
        .await?;
        Ok(DB::rows_affected(&result) > 0)
    }

    /// Fails unless `actor` may assign `category` to a transaction of
    /// `account_id`, right now: the category must belong to the account's
    /// household, be live (not archived), and be either household-wide or the
    /// actor's own. [`StoreError::NotFound`] in every other case, so another
    /// member's personal category never leaks. Run inside the same exclusive
    /// transaction as the write, so an archive or a household change cannot
    /// slip in between.
    async fn ensure_category_pickable(
        tx: &mut sqlx::Transaction<'_, DB>,
        actor: UserId,
        account_id: AccountId,
        category: CategoryId,
    ) -> Result<(), StoreError> {
        let row = sqlx::query(
            "SELECT c.household_id AS household_id, c.owner_user_id AS owner_user_id, \
                    c.archived_at AS archived_at \
             FROM categories c JOIN accounts a ON a.id = $2 AND a.household_id = c.household_id \
             WHERE c.id = $1",
        )
        .bind(Self::id(category.as_u128()))
        .bind(Self::id(account_id.as_u128()))
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(StoreError::NotFound)?;
        if Self::get_opt_ts(&row, "archived_at")?.is_some() {
            return Err(StoreError::NotFound);
        }
        match Self::get_opt_id(&row, "owner_user_id")? {
            None => Ok(()),
            Some(owner) if owner == actor.as_u128() => Ok(()),
            Some(_) => Err(StoreError::NotFound),
        }
    }

    /// Fails unless `actor`'s grant on the account allows `action` right
    /// now: [`StoreError::NotFound`] without a grant (the account is
    /// invisible to them, or does not exist), [`StoreError::Forbidden`]
    /// when their permission is too low. Called first inside a
    /// [`Self::begin_exclusive`] transaction, so it sees every change
    /// committed before it (such as another owner revoking `actor`) and no
    /// access change can commit before the write does.
    async fn ensure_actor_allows(
        tx: &mut sqlx::Transaction<'_, DB>,
        actor: UserId,
        account_id: AccountId,
        action: Action,
    ) -> Result<(), StoreError> {
        let row = sqlx::query(
            "SELECT permission FROM account_access WHERE account_id = $1 AND user_id = $2",
        )
        .bind(Self::id(account_id.as_u128()))
        .bind(Self::id(actor.as_u128()))
        .fetch_optional(&mut **tx)
        .await?;
        let Some(row) = row else {
            return Err(StoreError::NotFound);
        };
        let permission = permission_from_text(&row.try_get::<String, _>("permission")?)?;
        if permission.allows(action) {
            Ok(())
        } else {
            Err(StoreError::Forbidden)
        }
    }

    /// Fails with [`StoreError::LastOwner`] when the account has no owner
    /// left. Called inside the write transaction (under
    /// [`Dialect::WRITE_LOCK`] on PostgreSQL, the single writer connection
    /// on SQLite) after the change, so returning the error rolls it back
    /// and two concurrent demotions cannot both pass.
    async fn ensure_owner_left(
        tx: &mut sqlx::Transaction<'_, DB>,
        account_id: AccountId,
    ) -> Result<(), StoreError> {
        let owners: i64 = sqlx::query(
            "SELECT COUNT(*) AS n FROM account_access WHERE account_id = $1 AND permission = $2",
        )
        .bind(Self::id(account_id.as_u128()))
        .bind(permission_to_text(Permission::Owner).to_owned())
        .fetch_one(&mut **tx)
        .await?
        .try_get("n")?;
        if owners > 0 {
            Ok(())
        } else {
            Err(StoreError::LastOwner)
        }
    }

    /// The household of an account, read inside `tx`.
    async fn account_household(
        tx: &mut sqlx::Transaction<'_, DB>,
        account_id: AccountId,
    ) -> Result<HouseholdId, StoreError> {
        let row = sqlx::query("SELECT household_id FROM accounts WHERE id = $1")
            .bind(Self::id(account_id.as_u128()))
            .fetch_optional(&mut **tx)
            .await?
            .ok_or(StoreError::MissingReference)?;
        Ok(HouseholdId::from_u128(Self::get_id(&row, "household_id")?))
    }

    /// Pairs the household's booked transactions that are in no transfer
    /// yet (see [`pair_transfers`]) and records the new transfers. Runs
    /// inside a [`Self::begin_exclusive`] transaction, so two detections
    /// never race and an existing transfer is never re-paired.
    async fn link_transfers(
        tx: &mut sqlx::Transaction<'_, DB>,
        household_id: HouseholdId,
    ) -> Result<u64, StoreError> {
        let candidates: Vec<TransferCandidate> = sqlx::query(
            "SELECT t.id, t.account_id, t.booking_date, t.amount_minor, t.currency, t.remote_id \
             FROM transactions t JOIN accounts a ON a.id = t.account_id \
             WHERE a.household_id = $1 AND t.status = $2 \
             AND NOT EXISTS (SELECT 1 FROM transfer_links l \
                 WHERE l.outflow_id = t.id OR l.inflow_id = t.id)",
        )
        .bind(Self::id(household_id.as_u128()))
        .bind(status_to_text(TransactionStatus::Booked).to_owned())
        .fetch_all(&mut **tx)
        .await?
        .iter()
        .map(|row| {
            let currency = Currency::new(&row.try_get::<String, _>("currency")?)
                .map_err(|_| StoreError::Corrupt("currency"))?;
            Ok(TransferCandidate {
                id: TransactionId::from_u128(Self::get_id(row, "id")?),
                account_id: AccountId::from_u128(Self::get_id(row, "account_id")?),
                booking_date: date_from_db(row.try_get("booking_date")?)?,
                amount: Money::from_minor(row.try_get("amount_minor")?, currency),
                // Booked bank rows always carry the bank's id; only a
                // member's own entry has none.
                manual: row.try_get::<Option<String>, _>("remote_id")?.is_none(),
            })
        })
        .collect::<Result<_, StoreError>>()?;
        if candidates.len() < 2 {
            return Ok(0);
        }
        let accesses: Vec<AccountAccess> = sqlx::query(
            "SELECT aa.account_id, aa.user_id, aa.permission \
             FROM account_access aa JOIN accounts a ON a.id = aa.account_id \
             WHERE a.household_id = $1",
        )
        .bind(Self::id(household_id.as_u128()))
        .fetch_all(&mut **tx)
        .await?
        .iter()
        .map(Self::decode_access)
        .collect::<Result<_, _>>()?;
        let pairs = pair_transfers(&candidates, &accesses);
        let created_at = now();
        for pair in &pairs {
            sqlx::query(
                "INSERT INTO transfer_links (outflow_id, inflow_id, created_at) VALUES ($1, $2, $3)",
            )
            .bind(Self::id(pair.outflow.as_u128()))
            .bind(Self::id(pair.inflow.as_u128()))
            .bind(Self::ts(created_at))
            .execute(&mut **tx)
            .await?;
        }
        Ok(u64::try_from(pairs.len()).unwrap_or(u64::MAX))
    }

    /// Activates the pending sources `user_id`'s connections hold on
    /// `account_id`: the owner shared the account, so those connections may
    /// feed it now. They stay non-authoritative.
    async fn activate_pending_sources<'c, E>(
        executor: E,
        account_id: AccountId,
        user_id: UserId,
    ) -> Result<(), StoreError>
    where
        E: Executor<'c, Database = DB>,
    {
        sqlx::query(
            "UPDATE account_sources SET state = $1, authoritative = 0 \
             WHERE account_id = $2 AND state = $3 \
             AND connection_id IN (SELECT c.id FROM bank_connections c \
                 JOIN accounts a ON a.household_id = c.household_id \
                 WHERE a.id = $2 AND c.owner_user_id = $4)",
        )
        .bind(source_state_to_text(SourceState::Active).to_owned())
        .bind(Self::id(account_id.as_u128()))
        .bind(source_state_to_text(SourceState::PendingClaim).to_owned())
        .bind(Self::id(user_id.as_u128()))
        .execute(executor)
        .await?;
        Ok(())
    }

    /// Upserts one source inside `tx`, keeping at most one authoritative
    /// source per account.
    async fn put_account_source(
        tx: &mut sqlx::Transaction<'_, DB>,
        source: NewAccountSource,
    ) -> Result<AccountSource, StoreError> {
        let result = sqlx::query(
            "INSERT INTO account_sources \
             (id, account_id, connection_id, remote_account_id, authoritative, state) \
             SELECT $1, a.id, c.id, $4, $5, $6 FROM accounts a \
             JOIN bank_connections c ON c.id = $3 AND c.household_id = a.household_id \
             WHERE a.id = $2 \
             ON CONFLICT (connection_id, remote_account_id) DO UPDATE SET \
               account_id = excluded.account_id, \
               authoritative = excluded.authoritative, \
               state = excluded.state",
        )
        .bind(Self::id(
            solde_core_domain::AccountSourceId::from_u128(new_id()).as_u128(),
        ))
        .bind(Self::id(source.account_id.as_u128()))
        .bind(Self::id(source.connection_id.as_u128()))
        .bind(source.remote_account_id.clone())
        .bind(i64::from(source.authoritative))
        .bind(source_state_to_text(source.state).to_owned())
        .execute(&mut **tx)
        .await?;
        if DB::rows_affected(&result) == 0 {
            return Err(StoreError::MissingReference);
        }
        if source.authoritative {
            // One authoritative source per account.
            sqlx::query(
                "UPDATE account_sources SET authoritative = 0 \
                 WHERE account_id = $1 AND connection_id <> $2 AND authoritative = 1",
            )
            .bind(Self::id(source.account_id.as_u128()))
            .bind(Self::id(source.connection_id.as_u128()))
            .execute(&mut **tx)
            .await?;
        }
        let row = sqlx::query(select!(
            account_source_columns,
            "FROM account_sources WHERE connection_id = $1 AND remote_account_id = $2"
        ))
        .bind(Self::id(source.connection_id.as_u128()))
        .bind(source.remote_account_id)
        .fetch_one(&mut **tx)
        .await?;
        Self::decode_account_source(&row)
    }

    /// One claim, read inside `tx`.
    async fn select_account_claim(
        tx: &mut sqlx::Transaction<'_, DB>,
        id: AccountClaimId,
    ) -> Result<Option<AccountClaim>, StoreError> {
        let row = sqlx::query(select!(
            account_claim_columns,
            "FROM account_claims WHERE id = $1"
        ))
        .bind(Self::id(id.as_u128()))
        .fetch_optional(&mut **tx)
        .await?;
        row.as_ref().map(Self::decode_account_claim).transpose()
    }

    /// One claim by its natural key, read inside `tx`.
    async fn select_account_claim_by_key(
        tx: &mut sqlx::Transaction<'_, DB>,
        household_id: HouseholdId,
        iban: &str,
        requester_user_id: UserId,
    ) -> Result<Option<AccountClaim>, StoreError> {
        let row = sqlx::query(select!(
            account_claim_columns,
            "FROM account_claims WHERE household_id = $1 AND iban = $2 AND requester_user_id = $3"
        ))
        .bind(Self::id(household_id.as_u128()))
        .bind(normalize_iban(iban))
        .bind(Self::id(requester_user_id.as_u128()))
        .fetch_optional(&mut **tx)
        .await?;
        row.as_ref().map(Self::decode_account_claim).transpose()
    }

    /// The connection's active job, read inside `tx`.
    async fn select_active_job(
        tx: &mut sqlx::Transaction<'_, DB>,
        connection_id: ConnectionId,
    ) -> Result<Option<SyncJob>, StoreError> {
        let row = sqlx::query(active_job_select!())
            .bind(Self::id(connection_id.as_u128()))
            .fetch_optional(&mut **tx)
            .await?;
        row.as_ref().map(Self::decode_sync_job).transpose()
    }
}

#[async_trait]
impl<DB> Store for SqlStore<DB>
where
    DB: Dialect,
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    DB::Arguments: IntoArguments<DB>,
    for<'a> &'a str: ColumnIndex<DB::Row>,
    for<'q> i64: sqlx::Encode<'q, DB> + sqlx::Type<DB>,
    for<'r> i64: sqlx::Decode<'r, DB>,
    for<'q> String: sqlx::Encode<'q, DB> + sqlx::Type<DB>,
    for<'r> String: sqlx::Decode<'r, DB>,
    for<'q> NaiveDate: sqlx::Encode<'q, DB> + sqlx::Type<DB>,
    for<'r> NaiveDate: sqlx::Decode<'r, DB>,
    for<'q> Option<i64>: sqlx::Encode<'q, DB>,
    for<'q> Option<String>: sqlx::Encode<'q, DB>,
    for<'q> Option<NaiveDate>: sqlx::Encode<'q, DB>,
    for<'q> Option<DB::Timestamp>: sqlx::Encode<'q, DB>,
    for<'q> Option<DB::Id>: sqlx::Encode<'q, DB>,
{
    fn backend(&self) -> Backend {
        DB::BACKEND
    }

    async fn schema_version(&self) -> Result<i64, StoreError> {
        Ok(
            sqlx::query("SELECT COALESCE(MAX(version), 0) AS v FROM schema_meta")
                .fetch_one(&self.reader)
                .await?
                .try_get("v")?,
        )
    }

    async fn bootstrap(
        &self,
        household_name: &str,
        admin: NewMember,
    ) -> Result<(Household, User), StoreError> {
        let mut tx = self.begin_exclusive().await?;
        let existing: i64 = sqlx::query("SELECT COUNT(*) AS n FROM households")
            .fetch_one(&mut *tx)
            .await?
            .try_get("n")?;
        if existing > 0 {
            return Err(StoreError::Conflict);
        }
        let household = Household {
            id: HouseholdId::from_u128(new_id()),
            name: household_name.to_owned(),
        };
        sqlx::query("INSERT INTO households (id, name, created_at) VALUES ($1, $2, $3)")
            .bind(Self::id(household.id.as_u128()))
            .bind(household.name.clone())
            .bind(Self::ts(now()))
            .execute(&mut *tx)
            .await?;
        let admin = NewUser {
            household_id: household.id,
            name: admin.name,
            email: admin.email,
            role: Role::Admin,
            password_hash: admin.password_hash,
        };
        let user = Self::insert_user(&mut *tx, new_id(), admin).await?;
        tx.commit().await?;
        Ok((household, user))
    }

    async fn is_bootstrapped(&self) -> Result<bool, StoreError> {
        let count: i64 = sqlx::query("SELECT COUNT(*) AS n FROM households")
            .fetch_one(&self.reader)
            .await?
            .try_get("n")?;
        Ok(count > 0)
    }

    async fn get_household(&self, id: HouseholdId) -> Result<Option<Household>, StoreError> {
        sqlx::query("SELECT id, name FROM households WHERE id = $1")
            .bind(Self::id(id.as_u128()))
            .fetch_optional(&self.reader)
            .await?
            .as_ref()
            .map(Self::decode_household)
            .transpose()
    }

    async fn create_user(&self, user: NewUser) -> Result<User, StoreError> {
        Self::insert_user(&self.writer, new_id(), user).await
    }

    async fn get_user(&self, id: UserId) -> Result<Option<User>, StoreError> {
        sqlx::query(select!(user_columns, "FROM users WHERE id = $1"))
            .bind(Self::id(id.as_u128()))
            .fetch_optional(&self.reader)
            .await?
            .as_ref()
            .map(Self::decode_user)
            .transpose()
    }

    async fn list_users(&self, household_id: HouseholdId) -> Result<Vec<User>, StoreError> {
        sqlx::query(select!(
            user_columns,
            "FROM users WHERE household_id = $1 ORDER BY created_at, id"
        ))
        .bind(Self::id(household_id.as_u128()))
        .fetch_all(&self.reader)
        .await?
        .iter()
        .map(Self::decode_user)
        .collect()
    }

    async fn find_credentials(&self, email: &str) -> Result<Option<UserCredentials>, StoreError> {
        let row = sqlx::query(select!(
            user_columns,
            ", password_hash FROM users WHERE email = $1"
        ))
        .bind(email.to_owned())
        .fetch_optional(&self.reader)
        .await?;
        row.map(|row| {
            Ok(UserCredentials {
                user: Self::decode_user(&row)?,
                password_hash: row.try_get("password_hash")?,
            })
        })
        .transpose()
    }

    async fn set_password_hash(&self, id: UserId, password_hash: &str) -> Result<(), StoreError> {
        let result = sqlx::query("UPDATE users SET password_hash = $1 WHERE id = $2")
            .bind(password_hash.to_owned())
            .bind(Self::id(id.as_u128()))
            .execute(&self.writer)
            .await?;
        if DB::rows_affected(&result) == 0 {
            return Err(StoreError::NotFound);
        }
        Ok(())
    }

    async fn create_session(&self, session: NewSession) -> Result<Session, StoreError> {
        let created = Session {
            id: uuid::Uuid::from_u128(new_id()),
            user_id: session.user_id,
            created_at: now(),
            expires_at: truncate(session.expires_at),
        };
        sqlx::query(
            "INSERT INTO sessions (id, user_id, token_hash, created_at, expires_at) \
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(Self::id(created.id.as_u128()))
        .bind(Self::id(created.user_id.as_u128()))
        .bind(session.token_hash)
        .bind(Self::ts(created.created_at))
        .bind(Self::ts(created.expires_at))
        .execute(&self.writer)
        .await?;
        Ok(created)
    }

    async fn find_session(
        &self,
        token_hash: &str,
        now: Timestamp,
    ) -> Result<Option<Session>, StoreError> {
        sqlx::query(select!(
            session_columns,
            "FROM sessions WHERE token_hash = $1 AND expires_at > $2"
        ))
        .bind(token_hash.to_owned())
        .bind(Self::ts(now))
        .fetch_optional(&self.reader)
        .await?
        .as_ref()
        .map(Self::decode_session)
        .transpose()
    }

    async fn delete_session(&self, token_hash: &str) -> Result<bool, StoreError> {
        let result = sqlx::query("DELETE FROM sessions WHERE token_hash = $1")
            .bind(token_hash.to_owned())
            .execute(&self.writer)
            .await?;
        Ok(DB::rows_affected(&result) > 0)
    }

    async fn delete_expired_sessions(&self, now: Timestamp) -> Result<u64, StoreError> {
        let result = sqlx::query("DELETE FROM sessions WHERE expires_at <= $1")
            .bind(Self::ts(now))
            .execute(&self.writer)
            .await?;
        Ok(DB::rows_affected(&result))
    }

    async fn create_api_token(&self, token: NewApiToken) -> Result<ApiToken, StoreError> {
        let created = ApiToken {
            id: uuid::Uuid::from_u128(new_id()),
            user_id: token.user_id,
            name: token.name,
            created_at: now(),
            expires_at: token.expires_at.map(truncate),
            last_used_at: None,
        };
        sqlx::query(
            "INSERT INTO api_tokens (id, user_id, name, token_hash, created_at, expires_at) \
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(Self::id(created.id.as_u128()))
        .bind(Self::id(created.user_id.as_u128()))
        .bind(created.name.clone())
        .bind(token.token_hash)
        .bind(Self::ts(created.created_at))
        .bind(created.expires_at.map(Self::ts))
        .execute(&self.writer)
        .await?;
        Ok(created)
    }

    async fn find_api_token(
        &self,
        token_hash: &str,
        now: Timestamp,
    ) -> Result<Option<ApiToken>, StoreError> {
        sqlx::query(select!(
            api_token_columns,
            "FROM api_tokens WHERE token_hash = $1 AND (expires_at IS NULL OR expires_at > $2)"
        ))
        .bind(token_hash.to_owned())
        .bind(Self::ts(now))
        .fetch_optional(&self.reader)
        .await?
        .as_ref()
        .map(Self::decode_api_token)
        .transpose()
    }

    async fn list_api_tokens(&self, user_id: UserId) -> Result<Vec<ApiToken>, StoreError> {
        sqlx::query(select!(
            api_token_columns,
            "FROM api_tokens WHERE user_id = $1 ORDER BY created_at, id"
        ))
        .bind(Self::id(user_id.as_u128()))
        .fetch_all(&self.reader)
        .await?
        .iter()
        .map(Self::decode_api_token)
        .collect()
    }

    async fn touch_api_token(&self, id: ApiTokenId, now: Timestamp) -> Result<(), StoreError> {
        let result = sqlx::query("UPDATE api_tokens SET last_used_at = $1 WHERE id = $2")
            .bind(Self::ts(now))
            .bind(Self::id(id.as_u128()))
            .execute(&self.writer)
            .await?;
        if DB::rows_affected(&result) == 0 {
            return Err(StoreError::NotFound);
        }
        Ok(())
    }

    async fn delete_api_token(&self, user_id: UserId, id: ApiTokenId) -> Result<bool, StoreError> {
        let result = sqlx::query("DELETE FROM api_tokens WHERE id = $1 AND user_id = $2")
            .bind(Self::id(id.as_u128()))
            .bind(Self::id(user_id.as_u128()))
            .execute(&self.writer)
            .await?;
        Ok(DB::rows_affected(&result) > 0)
    }

    async fn create_invitation(&self, invitation: NewInvitation) -> Result<Invitation, StoreError> {
        let created = Invitation {
            id: uuid::Uuid::from_u128(new_id()),
            household_id: invitation.household_id,
            role: invitation.role,
            created_by: invitation.created_by,
            created_at: now(),
            expires_at: truncate(invitation.expires_at),
            accepted_at: None,
            accepted_by: None,
        };
        sqlx::query(
            "INSERT INTO invitations \
             (id, household_id, role, token_hash, created_by, created_at, expires_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(Self::id(created.id.as_u128()))
        .bind(Self::id(created.household_id.as_u128()))
        .bind(role_to_text(created.role).to_owned())
        .bind(invitation.token_hash)
        .bind(Self::id(created.created_by.as_u128()))
        .bind(Self::ts(created.created_at))
        .bind(Self::ts(created.expires_at))
        .execute(&self.writer)
        .await?;
        Ok(created)
    }

    async fn revoke_invitation(
        &self,
        household_id: HouseholdId,
        id: InvitationId,
    ) -> Result<bool, StoreError> {
        // Conditional delete: an invitation accepted concurrently stays.
        let result = sqlx::query(
            "DELETE FROM invitations \
             WHERE id = $1 AND household_id = $2 AND accepted_at IS NULL",
        )
        .bind(Self::id(id.as_u128()))
        .bind(Self::id(household_id.as_u128()))
        .execute(&self.writer)
        .await?;
        Ok(DB::rows_affected(&result) > 0)
    }

    async fn find_invitation(
        &self,
        token_hash: &str,
        now: Timestamp,
    ) -> Result<Option<Invitation>, StoreError> {
        sqlx::query(select!(
            invitation_columns,
            "FROM invitations \
             WHERE token_hash = $1 AND accepted_at IS NULL AND expires_at > $2"
        ))
        .bind(token_hash.to_owned())
        .bind(Self::ts(now))
        .fetch_optional(&self.reader)
        .await?
        .as_ref()
        .map(Self::decode_invitation)
        .transpose()
    }

    async fn list_invitations(
        &self,
        household_id: HouseholdId,
    ) -> Result<Vec<Invitation>, StoreError> {
        sqlx::query(select!(
            invitation_columns,
            "FROM invitations WHERE household_id = $1 ORDER BY created_at DESC, id DESC"
        ))
        .bind(Self::id(household_id.as_u128()))
        .fetch_all(&self.reader)
        .await?
        .iter()
        .map(Self::decode_invitation)
        .collect()
    }

    async fn accept_invitation(
        &self,
        token_hash: &str,
        member: NewMember,
        now: Timestamp,
    ) -> Result<User, StoreError> {
        let mut tx = self.writer.begin().await?;
        // Claim the invitation first: the conditional UPDATE is atomic, so
        // two concurrent accepts cannot both succeed.
        let claimed = sqlx::query(
            "UPDATE invitations SET accepted_at = $1 \
             WHERE token_hash = $2 AND accepted_at IS NULL AND expires_at > $1 \
             RETURNING id, household_id, role",
        )
        .bind(Self::ts(now))
        .bind(token_hash.to_owned())
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(StoreError::NotFound)?;
        let invitation_id = Self::get_id(&claimed, "id")?;
        let new_user = NewUser {
            household_id: HouseholdId::from_u128(Self::get_id(&claimed, "household_id")?),
            name: member.name,
            email: member.email,
            role: role_from_text(&claimed.try_get::<String, _>("role")?)?,
            password_hash: member.password_hash,
        };
        let user = Self::insert_user(&mut *tx, new_id(), new_user).await?;
        sqlx::query("UPDATE invitations SET accepted_by = $1 WHERE id = $2")
            .bind(Self::id(user.id.as_u128()))
            .bind(Self::id(invitation_id))
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(user)
    }

    async fn create_account(
        &self,
        account: NewAccount,
        owner: UserId,
    ) -> Result<Account, StoreError> {
        let (iban, iban_normalized) = clean_iban(account.iban);
        let created = Account {
            id: AccountId::from_u128(new_id()),
            household_id: account.household_id,
            kind: account.kind,
            name: account.name,
            iban,
            currency: account.currency,
            balance: account
                .balance_minor
                .map(|minor| Money::from_minor(minor, account.currency)),
        };
        let mut tx = match &iban_normalized {
            // Serialized with every other such creation, so the duplicate
            // check still holds when the insert commits.
            Some(normalized) => {
                let mut tx = self.begin_exclusive().await?;
                let taken: i64 = sqlx::query(
                    "SELECT COUNT(*) AS n FROM accounts a \
                     JOIN account_access aa ON aa.account_id = a.id \
                     WHERE a.household_id = $1 AND aa.user_id = $2 AND a.iban_normalized = $3",
                )
                .bind(Self::id(created.household_id.as_u128()))
                .bind(Self::id(owner.as_u128()))
                .bind(normalized.clone())
                .fetch_one(&mut *tx)
                .await?
                .try_get("n")?;
                if taken > 0 {
                    return Err(StoreError::DuplicateIban);
                }
                tx
            }
            None => self.writer.begin().await?,
        };
        sqlx::query(
            "INSERT INTO accounts (id, household_id, kind, name, iban, iban_normalized, \
             currency, balance_minor, created_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
        )
        .bind(Self::id(created.id.as_u128()))
        .bind(Self::id(created.household_id.as_u128()))
        .bind(created.kind.to_string())
        .bind(created.name.clone())
        .bind(created.iban.clone())
        .bind(iban_normalized)
        .bind(created.currency.as_str().to_owned())
        .bind(account.balance_minor)
        .bind(Self::ts(now()))
        .execute(&mut *tx)
        .await?;
        let granted = Self::insert_access(&mut *tx, created.id, owner, Permission::Owner).await?;
        if !granted {
            // The owner is not a member of this household.
            return Err(StoreError::MissingReference);
        }
        tx.commit().await?;
        Ok(created)
    }

    async fn get_account(&self, id: AccountId) -> Result<Option<Account>, StoreError> {
        sqlx::query(select!(account_columns, "FROM accounts WHERE id = $1"))
            .bind(Self::id(id.as_u128()))
            .fetch_optional(&self.reader)
            .await?
            .as_ref()
            .map(Self::decode_account)
            .transpose()
    }

    async fn list_accounts(&self, household_id: HouseholdId) -> Result<Vec<Account>, StoreError> {
        sqlx::query(select!(
            account_columns,
            "FROM accounts WHERE household_id = $1 ORDER BY created_at, id"
        ))
        .bind(Self::id(household_id.as_u128()))
        .fetch_all(&self.reader)
        .await?
        .iter()
        .map(Self::decode_account)
        .collect()
    }

    async fn update_account(
        &self,
        actor: UserId,
        id: AccountId,
        changes: AccountChanges,
    ) -> Result<Account, StoreError> {
        let mut tx = self.begin_exclusive().await?;
        Self::ensure_actor_allows(&mut tx, actor, id, Action::Edit).await?;
        // One statement, scoped to the actor's household: an absent field
        // keeps the stored value, so concurrent edits of different fields
        // never undo each other.
        let set_balance = i64::from(changes.balance_minor.is_some());
        let row = sqlx::query(concat!(
            "UPDATE accounts SET name = COALESCE($1, name), \
             balance_minor = CASE WHEN $2 = 1 THEN $3 ELSE balance_minor END \
             WHERE id = $4 \
             AND household_id = (SELECT household_id FROM users WHERE id = $5) \
             RETURNING ",
            account_columns!()
        ))
        .bind(changes.name)
        .bind(set_balance)
        .bind(changes.balance_minor.flatten())
        .bind(Self::id(id.as_u128()))
        .bind(Self::id(actor.as_u128()))
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(StoreError::NotFound)?;
        let account = Self::decode_account(&row)?;
        tx.commit().await?;
        Ok(account)
    }

    async fn delete_account(&self, actor: UserId, id: AccountId) -> Result<bool, StoreError> {
        let mut tx = self.begin_exclusive().await?;
        Self::ensure_actor_allows(&mut tx, actor, id, Action::Delete).await?;
        // A pending or accepted decision dies with the account; a refusal
        // stays, with its target cleared by the foreign key, so the IBAN
        // keeps being ignored for its claimant.
        sqlx::query(
            "UPDATE account_claims SET status = $2, decided_at = $3 \
             WHERE target_account_id = $1 AND status IN ($4, $5)",
        )
        .bind(Self::id(id.as_u128()))
        .bind(claim_status_to_text(ClaimStatus::Cancelled).to_owned())
        .bind(Self::ts(now()))
        .bind(claim_status_to_text(ClaimStatus::Pending).to_owned())
        .bind(claim_status_to_text(ClaimStatus::Accepted).to_owned())
        .execute(&mut *tx)
        .await?;
        let result = sqlx::query("DELETE FROM accounts WHERE id = $1")
            .bind(Self::id(id.as_u128()))
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(DB::rows_affected(&result) > 0)
    }

    async fn list_household_access(
        &self,
        household_id: HouseholdId,
    ) -> Result<Vec<AccountAccess>, StoreError> {
        sqlx::query(
            "SELECT aa.account_id, aa.user_id, aa.permission \
             FROM account_access aa JOIN accounts a ON a.id = aa.account_id \
             WHERE a.household_id = $1 ORDER BY aa.account_id, aa.user_id",
        )
        .bind(Self::id(household_id.as_u128()))
        .fetch_all(&self.reader)
        .await?
        .iter()
        .map(Self::decode_access)
        .collect()
    }

    async fn list_account_access(
        &self,
        account_id: AccountId,
    ) -> Result<Vec<AccountAccess>, StoreError> {
        sqlx::query(
            "SELECT account_id, user_id, permission FROM account_access \
             WHERE account_id = $1 ORDER BY user_id",
        )
        .bind(Self::id(account_id.as_u128()))
        .fetch_all(&self.reader)
        .await?
        .iter()
        .map(Self::decode_access)
        .collect()
    }

    async fn set_account_access(
        &self,
        actor: UserId,
        access: AccountAccess,
    ) -> Result<(), StoreError> {
        let mut tx = self.begin_exclusive().await?;
        Self::ensure_actor_allows(&mut tx, actor, access.account_id, Action::Share).await?;
        let granted = Self::insert_access(
            &mut *tx,
            access.account_id,
            access.user_id,
            access.permission,
        )
        .await?;
        if !granted {
            return Err(StoreError::MissingReference);
        }
        Self::ensure_owner_left(&mut tx, access.account_id).await?;
        Self::activate_pending_sources(&mut *tx, access.account_id, access.user_id).await?;
        // An explicit share settles this member's claims on the account: a
        // pending or refused one becomes accepted, so a refusal never stands
        // while the source is active.
        sqlx::query(
            "UPDATE account_claims SET status = $2, decided_at = $3 \
             WHERE target_account_id = $1 AND requester_user_id = $4 \
             AND status IN ($5, $6)",
        )
        .bind(Self::id(access.account_id.as_u128()))
        .bind(claim_status_to_text(ClaimStatus::Accepted).to_owned())
        .bind(Self::ts(now()))
        .bind(Self::id(access.user_id.as_u128()))
        .bind(claim_status_to_text(ClaimStatus::Pending).to_owned())
        .bind(claim_status_to_text(ClaimStatus::Refused).to_owned())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn revoke_account_access(
        &self,
        actor: UserId,
        account_id: AccountId,
        user_id: UserId,
    ) -> Result<bool, StoreError> {
        let mut tx = self.begin_exclusive().await?;
        Self::ensure_actor_allows(&mut tx, actor, account_id, Action::Share).await?;
        let result =
            sqlx::query("DELETE FROM account_access WHERE account_id = $1 AND user_id = $2")
                .bind(Self::id(account_id.as_u128()))
                .bind(Self::id(user_id.as_u128()))
                .execute(&mut *tx)
                .await?;
        let deleted = DB::rows_affected(&result) > 0;
        if deleted {
            Self::ensure_owner_left(&mut tx, account_id).await?;
        }
        tx.commit().await?;
        Ok(deleted)
    }

    async fn create_transaction(
        &self,
        actor: UserId,
        transaction: NewTransaction,
    ) -> Result<Transaction, StoreError> {
        let booking_date = date_to_db(transaction.booking_date)?;
        let value_date = transaction.value_date.map(date_to_db).transpose()?;
        let created = Transaction {
            id: TransactionId::from_u128(new_id()),
            account_id: transaction.account_id,
            booking_date: transaction.booking_date,
            value_date: transaction.value_date,
            amount: transaction.amount,
            label: transaction.label,
            status: transaction.status,
            remote_id: None,
            occurrence_index: None,
            category: transaction.category,
            category_source: transaction
                .category
                .map_or(CategorySource::None, |_| CategorySource::Manual),
        };
        let mut tx = self.begin_exclusive().await?;
        Self::ensure_actor_allows(
            &mut tx,
            actor,
            created.account_id,
            Action::AddManualTransaction,
        )
        .await?;
        if let Some(category) = created.category {
            Self::ensure_category_pickable(&mut tx, actor, created.account_id, category).await?;
        }
        sqlx::query(
            "INSERT INTO transactions (id, account_id, booking_date, value_date, amount_minor, \
             currency, label, status, remote_id, occurrence_index, category_id, category_source, \
             created_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, NULL, NULL, $9, $10, $11)",
        )
        .bind(Self::id(created.id.as_u128()))
        .bind(Self::id(created.account_id.as_u128()))
        .bind(booking_date)
        .bind(value_date)
        .bind(created.amount.amount_minor())
        .bind(created.amount.currency().as_str().to_owned())
        .bind(created.label.clone())
        .bind(status_to_text(created.status).to_owned())
        .bind(
            created
                .category
                .map(|category| Self::id(category.as_u128())),
        )
        .bind(category_source_to_text(created.category_source).to_owned())
        .bind(Self::ts(now()))
        .execute(&mut *tx)
        .await?;
        if created.status == TransactionStatus::Booked {
            let household_id = Self::account_household(&mut tx, created.account_id).await?;
            Self::link_transfers(&mut tx, household_id).await?;
        }
        tx.commit().await?;
        Ok(created)
    }

    async fn get_transaction(&self, id: TransactionId) -> Result<Option<Transaction>, StoreError> {
        sqlx::query(select!(
            transaction_columns,
            "FROM transactions WHERE id = $1"
        ))
        .bind(Self::id(id.as_u128()))
        .fetch_optional(&self.reader)
        .await?
        .as_ref()
        .map(Self::decode_transaction)
        .transpose()
    }

    async fn list_transactions(
        &self,
        account_id: AccountId,
        limit: u32,
    ) -> Result<Vec<Transaction>, StoreError> {
        sqlx::query(select!(
            transaction_columns,
            "FROM transactions WHERE account_id = $1 \
             ORDER BY booking_date DESC, id DESC LIMIT $2"
        ))
        .bind(Self::id(account_id.as_u128()))
        .bind(i64::from(limit))
        .fetch_all(&self.reader)
        .await?
        .iter()
        .map(Self::decode_transaction)
        .collect()
    }

    async fn list_transactions_in_accounts(
        &self,
        account_ids: &[AccountId],
        filters: TransactionListFilters,
        after: Option<TransactionCursor>,
        limit: u32,
    ) -> Result<Vec<Transaction>, StoreError> {
        if account_ids.is_empty() {
            return Ok(Vec::new());
        }
        let TransactionListFilters {
            category: filter,
            from,
            to,
        } = filters;
        let mut next_param = account_ids.len() + 1;
        let category_filter = match filter {
            TransactionCategoryFilter::Any => String::new(),
            TransactionCategoryFilter::Uncategorized => " AND category_id IS NULL".to_owned(),
            TransactionCategoryFilter::Category(_) => {
                let param = next_param;
                next_param += 1;
                format!(" AND category_id = ${param}")
            }
        };
        let from_filter = if from.is_some() {
            let param = next_param;
            next_param += 1;
            format!(" AND booking_date >= ${param}")
        } else {
            String::new()
        };
        let to_filter = if to.is_some() {
            let param = next_param;
            next_param += 1;
            format!(" AND booking_date <= ${param}")
        } else {
            String::new()
        };
        let cursor_filter = if after.is_some() {
            let date_param = next_param;
            let id_param = date_param + 1;
            next_param += 2;
            format!(
                " AND (booking_date < ${date_param} \
                 OR (booking_date = ${date_param} AND id < ${id_param}))"
            )
        } else {
            String::new()
        };
        let limit_param = next_param;
        let sql = format!(
            "SELECT {} FROM transactions \
             WHERE account_id IN ({}){category_filter}{from_filter}{to_filter}{cursor_filter} \
             ORDER BY booking_date DESC, id DESC LIMIT ${limit_param}",
            transaction_columns!(),
            placeholders(account_ids.len(), 1),
        );
        let mut query = sqlx::query(sqlx::AssertSqlSafe(sql));
        for account_id in account_ids {
            query = query.bind(Self::id(account_id.as_u128()));
        }
        if let TransactionCategoryFilter::Category(category) = filter {
            query = query.bind(Self::id(category.as_u128()));
        }
        if let Some(from) = from {
            query = query.bind(date_to_db(from)?);
        }
        if let Some(to) = to {
            query = query.bind(date_to_db(to)?);
        }
        if let Some(after) = after {
            let date = date_to_db(after.booking_date)?;
            query = query.bind(date).bind(Self::id(after.id.as_u128()));
        }
        query
            .bind(i64::from(limit))
            .fetch_all(&self.reader)
            .await?
            .iter()
            .map(Self::decode_transaction)
            .collect()
    }

    async fn list_uncategorized_transactions(
        &self,
        account_id: AccountId,
        limit: u32,
    ) -> Result<Vec<Transaction>, StoreError> {
        sqlx::query(select!(
            transaction_columns,
            "FROM transactions WHERE account_id = $1 AND category_source = $2 \
             ORDER BY booking_date DESC, id DESC LIMIT $3"
        ))
        .bind(Self::id(account_id.as_u128()))
        .bind(category_source_to_text(CategorySource::None).to_owned())
        .bind(i64::from(limit))
        .fetch_all(&self.reader)
        .await?
        .iter()
        .map(Self::decode_transaction)
        .collect()
    }

    async fn list_account_transfers(
        &self,
        account_id: AccountId,
    ) -> Result<Vec<TransferLink>, StoreError> {
        sqlx::query(
            "SELECT l.outflow_id, o.account_id AS outflow_account, \
                    l.inflow_id, i.account_id AS inflow_account \
             FROM transfer_links l \
             JOIN transactions o ON o.id = l.outflow_id \
             JOIN transactions i ON i.id = l.inflow_id \
             WHERE o.account_id = $1 OR i.account_id = $1 \
             ORDER BY l.outflow_id",
        )
        .bind(Self::id(account_id.as_u128()))
        .fetch_all(&self.reader)
        .await?
        .iter()
        .map(|row| {
            Ok(TransferLink {
                outflow: TransactionId::from_u128(Self::get_id(row, "outflow_id")?),
                outflow_account: AccountId::from_u128(Self::get_id(row, "outflow_account")?),
                inflow: TransactionId::from_u128(Self::get_id(row, "inflow_id")?),
                inflow_account: AccountId::from_u128(Self::get_id(row, "inflow_account")?),
            })
        })
        .collect()
    }

    async fn detect_transfers(&self, household_id: HouseholdId) -> Result<u64, StoreError> {
        let mut tx = self.begin_exclusive().await?;
        let added = Self::link_transfers(&mut tx, household_id).await?;
        tx.commit().await?;
        Ok(added)
    }

    async fn booked_totals(
        &self,
        household_id: HouseholdId,
    ) -> Result<HashMap<AccountId, i128>, StoreError> {
        // A plain `SUM(amount_minor)` overflows (an error on SQLite) once
        // the total leaves the `i64` range, which stored amounts allow. So
        // each amount is split into its high 32 bits (arithmetic shift, so
        // signed) and its low 32 bits (unsigned), each summed on its own:
        // neither sum can overflow before billions of rows. Rust adds them
        // back exactly in `i128`. `CAST(... AS BIGINT)` turns PostgreSQL's
        // `NUMERIC` sum back into an integer and is a no-op on SQLite.
        sqlx::query(
            "SELECT t.account_id AS account_id, \
                    CAST(SUM(t.amount_minor >> 32) AS BIGINT) AS high, \
                    CAST(SUM(t.amount_minor & 4294967295) AS BIGINT) AS low \
             FROM transactions t JOIN accounts a ON a.id = t.account_id \
             WHERE a.household_id = $1 AND t.status = $2 AND t.currency = a.currency \
             GROUP BY t.account_id",
        )
        .bind(Self::id(household_id.as_u128()))
        .bind(status_to_text(TransactionStatus::Booked).to_owned())
        .fetch_all(&self.reader)
        .await?
        .iter()
        .map(|row| {
            let account_id = AccountId::from_u128(Self::get_id(row, "account_id")?);
            let high: i64 = row.try_get("high")?;
            let low: i64 = row.try_get("low")?;
            Ok((account_id, (i128::from(high) << 32) + i128::from(low)))
        })
        .collect()
    }

    // --- Monthly budgets ---------------------------------------------

    async fn create_budget(&self, budget: NewBudget) -> Result<Budget, StoreError> {
        let id = new_id();
        let mut tx = self.begin_exclusive().await?;
        let row = sqlx::query(concat!(
            "INSERT INTO budgets (id, user_id, category_id, currency, limit_minor, created_at) \
             SELECT $1, $2, $3, $4, $5, $6 \
             FROM users u JOIN categories c ON c.household_id = u.household_id \
             WHERE u.id = $2 AND c.id = $3 \
               AND c.kind = 'expense' AND c.archived_at IS NULL \
             RETURNING ",
            budget_columns!()
        ))
        .bind(Self::id(id))
        .bind(Self::id(budget.user_id.as_u128()))
        .bind(Self::id(budget.category_id.as_u128()))
        .bind(budget.currency.as_str().to_owned())
        .bind(budget.limit_minor)
        .bind(Self::ts(now()))
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(StoreError::NotFound)?;
        let budget = Self::decode_budget(&row)?;
        tx.commit().await?;
        Ok(budget)
    }

    async fn list_budgets(&self, user_id: UserId) -> Result<Vec<Budget>, StoreError> {
        sqlx::query(select!(
            budget_columns,
            "FROM budgets WHERE user_id = $1 ORDER BY created_at, id"
        ))
        .bind(Self::id(user_id.as_u128()))
        .fetch_all(&self.reader)
        .await?
        .iter()
        .map(Self::decode_budget)
        .collect()
    }

    async fn get_budget(
        &self,
        user_id: UserId,
        id: BudgetId,
    ) -> Result<Option<Budget>, StoreError> {
        sqlx::query(select!(
            budget_columns,
            "FROM budgets WHERE id = $1 AND user_id = $2"
        ))
        .bind(Self::id(id.as_u128()))
        .bind(Self::id(user_id.as_u128()))
        .fetch_optional(&self.reader)
        .await?
        .as_ref()
        .map(Self::decode_budget)
        .transpose()
    }

    async fn list_budget_transactions(
        &self,
        query: BudgetTransactionsQuery<'_>,
    ) -> Result<Vec<Transaction>, StoreError> {
        let BudgetTransactionsQuery {
            user_id,
            id,
            account_ids,
            start,
            end,
            after,
            limit,
        } = query;
        if account_ids.is_empty() {
            return Ok(Vec::new());
        }
        let status_param = 3 + account_ids.len();
        let start_param = status_param + 1;
        let end_param = start_param + 1;
        let mut next_param = end_param + usize::from(end.is_some());
        let end_filter = if end.is_some() {
            format!(" AND t.booking_date < ${end_param}")
        } else {
            String::new()
        };
        let cursor_filter = if after.is_some() {
            let date_param = next_param;
            let id_param = date_param + 1;
            next_param += 2;
            format!(
                " AND (t.booking_date < ${date_param} \
                 OR (t.booking_date = ${date_param} AND t.id < ${id_param}))"
            )
        } else {
            String::new()
        };
        let limit_param = next_param;
        let sql = format!(
            "SELECT {} FROM transactions t \
             JOIN budgets b ON b.category_id = t.category_id AND b.currency = t.currency \
             WHERE b.id = $1 AND b.user_id = $2 AND t.account_id IN ({}) \
               AND t.status = ${status_param} AND t.amount_minor < 0 \
               AND NOT EXISTS (SELECT 1 FROM transfer_links l \
                               WHERE l.outflow_id = t.id OR l.inflow_id = t.id) \
               AND t.booking_date >= ${start_param}{end_filter}{cursor_filter} \
             ORDER BY t.booking_date DESC, t.id DESC \
             LIMIT ${limit_param}",
            joined_transaction_columns!(),
            placeholders(account_ids.len(), 3),
        );
        let mut query = sqlx::query(sqlx::AssertSqlSafe(sql));
        query = query
            .bind(Self::id(id.as_u128()))
            .bind(Self::id(user_id.as_u128()));
        for account_id in account_ids {
            query = query.bind(Self::id(account_id.as_u128()));
        }
        query = query
            .bind(status_to_text(TransactionStatus::Booked).to_owned())
            .bind(date_to_db(start)?);
        if let Some(end) = end {
            query = query.bind(date_to_db(end)?);
        }
        if let Some(after) = after {
            let date = date_to_db(after.booking_date)?;
            query = query.bind(date).bind(Self::id(after.id.as_u128()));
        }
        query
            .bind(i64::from(limit))
            .fetch_all(&self.reader)
            .await?
            .iter()
            .map(Self::decode_transaction)
            .collect()
    }

    async fn update_budget_limit(
        &self,
        user_id: UserId,
        id: BudgetId,
        limit_minor: i64,
    ) -> Result<Budget, StoreError> {
        let row = sqlx::query(concat!(
            "UPDATE budgets SET limit_minor = $1 \
             WHERE id = $2 AND user_id = $3 RETURNING ",
            budget_columns!()
        ))
        .bind(limit_minor)
        .bind(Self::id(id.as_u128()))
        .bind(Self::id(user_id.as_u128()))
        .fetch_optional(&self.writer)
        .await?
        .ok_or(StoreError::NotFound)?;
        Self::decode_budget(&row)
    }

    async fn delete_budget(&self, user_id: UserId, id: BudgetId) -> Result<bool, StoreError> {
        let result = sqlx::query("DELETE FROM budgets WHERE id = $1 AND user_id = $2")
            .bind(Self::id(id.as_u128()))
            .bind(Self::id(user_id.as_u128()))
            .execute(&self.writer)
            .await?;
        Ok(DB::rows_affected(&result) > 0)
    }

    async fn budget_spending(
        &self,
        budget_ids: &[BudgetId],
        account_ids: &[AccountId],
        start: Date,
        end: Option<Date>,
    ) -> Result<HashMap<BudgetId, i128>, StoreError> {
        if budget_ids.is_empty() || account_ids.is_empty() {
            return Ok(HashMap::new());
        }
        // Same overflow-free split as `booked_totals`: a plain
        // `SUM(amount_minor)` can leave the `i64` range once amounts add up.
        let status_param = 1 + budget_ids.len() + account_ids.len();
        let start_param = status_param + 1;
        let end_param = start_param + 1;
        // A NULL parameter in `IS NULL` has no type PostgreSQL can infer, so
        // an open-ended range simply omits the upper bound.
        let end_filter = if end.is_some() {
            format!(" AND t.booking_date < ${end_param}")
        } else {
            String::new()
        };
        let sql = format!(
            "SELECT b.id AS budget_id, \
                    CAST(SUM(t.amount_minor >> 32) AS BIGINT) AS high, \
                    CAST(SUM(t.amount_minor & 4294967295) AS BIGINT) AS low \
             FROM budgets b \
             JOIN transactions t ON t.category_id = b.category_id AND t.currency = b.currency \
             WHERE b.id IN ({}) AND t.account_id IN ({}) \
               AND t.status = ${status_param} AND t.amount_minor < 0 \
               AND NOT EXISTS (SELECT 1 FROM transfer_links l \
                               WHERE l.outflow_id = t.id OR l.inflow_id = t.id) \
               AND t.booking_date >= ${start_param}{end_filter} \
             GROUP BY b.id",
            placeholders(budget_ids.len(), 1),
            placeholders(account_ids.len(), 1 + budget_ids.len()),
        );
        let mut query = sqlx::query(sqlx::AssertSqlSafe(sql));
        for id in budget_ids {
            query = query.bind(Self::id(id.as_u128()));
        }
        for id in account_ids {
            query = query.bind(Self::id(id.as_u128()));
        }
        query = query
            .bind(status_to_text(TransactionStatus::Booked).to_owned())
            .bind(date_to_db(start)?);
        if let Some(end) = end {
            query = query.bind(date_to_db(end)?);
        }
        let rows = query.fetch_all(&self.reader).await?;
        rows.iter()
            .map(|row| {
                let budget_id = BudgetId::from_u128(Self::get_id(row, "budget_id")?);
                let high: i64 = row.try_get("high")?;
                let low: i64 = row.try_get("low")?;
                Ok((budget_id, (i128::from(high) << 32) + i128::from(low)))
            })
            .collect()
    }

    // --- Categories ---------------------------------------------------

    async fn create_category(&self, category: NewCategory) -> Result<Category, StoreError> {
        let created = Category {
            id: CategoryId::from_u128(new_id()),
            household_id: category.household_id,
            scope: category.scope,
            key: category.key,
            name: category.name,
            kind: category.kind,
            color: category.color,
            custom_color: category.custom_color,
            archived: false,
        };
        sqlx::query(
            "INSERT INTO categories \
             (id, household_id, owner_user_id, key, name, kind, color, custom_color, archived_at, \
              created_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, NULL, $9)",
        )
        .bind(Self::id(created.id.as_u128()))
        .bind(Self::id(created.household_id.as_u128()))
        .bind(created.scope.owner().map(|owner| Self::id(owner.as_u128())))
        .bind(created.key.clone())
        .bind(created.name.clone())
        .bind(created.kind.as_str().to_owned())
        .bind(created.color.as_str().to_owned())
        .bind(
            created
                .custom_color
                .as_ref()
                .map(|color| color.as_str().to_owned()),
        )
        .bind(Self::ts(now()))
        .execute(&self.writer)
        .await?;
        Ok(created)
    }

    async fn get_category(&self, id: CategoryId) -> Result<Option<Category>, StoreError> {
        sqlx::query(select!(category_columns, "FROM categories WHERE id = $1"))
            .bind(Self::id(id.as_u128()))
            .fetch_optional(&self.reader)
            .await?
            .as_ref()
            .map(Self::decode_category)
            .transpose()
    }

    async fn list_categories(
        &self,
        household_id: HouseholdId,
    ) -> Result<Vec<Category>, StoreError> {
        sqlx::query(select!(
            category_columns,
            "FROM categories WHERE household_id = $1 \
             ORDER BY (owner_user_id IS NOT NULL), created_at, id"
        ))
        .bind(Self::id(household_id.as_u128()))
        .fetch_all(&self.reader)
        .await?
        .iter()
        .map(Self::decode_category)
        .collect()
    }

    async fn update_category(
        &self,
        id: CategoryId,
        changes: CategoryChanges,
    ) -> Result<Category, StoreError> {
        let mut tx = self.begin_exclusive().await?;
        let row = sqlx::query(select!(category_columns, "FROM categories WHERE id = $1"))
            .bind(Self::id(id.as_u128()))
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(StoreError::NotFound)?;
        let current = Self::decode_category(&row)?;
        let was_expense = current.kind == CategoryKind::Expense;
        let updated = Category {
            name: changes.name.unwrap_or(current.name),
            kind: changes.kind.unwrap_or(current.kind),
            color: changes.color.unwrap_or(current.color),
            custom_color: changes.custom_color.unwrap_or(current.custom_color),
            ..current
        };
        if was_expense && updated.kind == CategoryKind::Income {
            // Any member's budget on the category would become meaningless.
            // The probe is deliberately household-wide: changing the kind is
            // an admin action, and the refusal must hold for every member.
            let budget = sqlx::query("SELECT 1 FROM budgets WHERE category_id = $1 LIMIT 1")
                .bind(Self::id(updated.id.as_u128()))
                .fetch_optional(&mut *tx)
                .await?;
            if budget.is_some() {
                return Err(StoreError::CategoryInUse);
            }
        }
        sqlx::query(
            "UPDATE categories SET name = $1, kind = $2, color = $3, custom_color = $4 \
             WHERE id = $5",
        )
        .bind(updated.name.clone())
        .bind(updated.kind.as_str().to_owned())
        .bind(updated.color.as_str().to_owned())
        .bind(
            updated
                .custom_color
                .as_ref()
                .map(|color| color.as_str().to_owned()),
        )
        .bind(Self::id(updated.id.as_u128()))
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(updated)
    }

    async fn archive_category(&self, id: CategoryId) -> Result<Category, StoreError> {
        let mut tx = self.begin_exclusive().await?;
        // The rules aiming at this category go with it, in the same
        // transaction: restoring the category never resurrects them, and a
        // transaction already classified keeps the (archived) category.
        sqlx::query("DELETE FROM categorization_rules WHERE category_id = $1")
            .bind(Self::id(id.as_u128()))
            .execute(&mut *tx)
            .await?;
        let row = sqlx::query(
            "UPDATE categories SET archived_at = COALESCE(archived_at, $1) WHERE id = $2 \
             RETURNING id, household_id, owner_user_id, key, name, kind, color, custom_color, archived_at",
        )
        .bind(Self::ts(now()))
        .bind(Self::id(id.as_u128()))
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(StoreError::NotFound)?;
        let archived = Self::decode_category(&row)?;
        tx.commit().await?;
        Ok(archived)
    }

    async fn promote_category(
        &self,
        actor: UserId,
        id: CategoryId,
        transaction_id: TransactionId,
    ) -> Result<Category, StoreError> {
        let mut tx = self.begin_exclusive().await?;
        let row = sqlx::query(
            "SELECT account_id AS account_id, category_id AS category_id \
             FROM transactions WHERE id = $1",
        )
        .bind(Self::id(transaction_id.as_u128()))
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(StoreError::NotFound)?;
        let account_id = AccountId::from_u128(Self::get_id(&row, "account_id")?);
        if Self::get_opt_id(&row, "category_id")? != Some(id.as_u128()) {
            return Err(StoreError::NotFound);
        }
        Self::ensure_actor_allows(&mut tx, actor, account_id, Action::View).await?;
        let row = sqlx::query(
            "UPDATE categories SET owner_user_id = NULL \
             WHERE id = $1 \
               AND household_id = (SELECT household_id FROM accounts WHERE id = $2) \
             RETURNING id, household_id, owner_user_id, key, name, kind, color, custom_color, archived_at",
        )
        .bind(Self::id(id.as_u128()))
        .bind(Self::id(account_id.as_u128()))
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(StoreError::NotFound)?;
        let promoted = Self::decode_category(&row)?;
        tx.commit().await?;
        Ok(promoted)
    }

    async fn unarchive_category(&self, id: CategoryId) -> Result<Category, StoreError> {
        let row = sqlx::query(
            "UPDATE categories SET archived_at = NULL WHERE id = $1 \
             RETURNING id, household_id, owner_user_id, key, name, kind, color, custom_color, archived_at",
        )
        .bind(Self::id(id.as_u128()))
        .fetch_optional(&self.writer)
        .await?
        .ok_or(StoreError::NotFound)?;
        Self::decode_category(&row)
    }

    async fn set_transaction_category(
        &self,
        actor: UserId,
        id: TransactionId,
        category: Option<CategoryId>,
    ) -> Result<Transaction, StoreError> {
        let mut tx = self.begin_exclusive().await?;
        let row = sqlx::query("SELECT account_id FROM transactions WHERE id = $1")
            .bind(Self::id(id.as_u128()))
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(StoreError::NotFound)?;
        let account_id = AccountId::from_u128(Self::get_id(&row, "account_id")?);
        Self::ensure_actor_allows(&mut tx, actor, account_id, Action::Recategorize).await?;
        if let Some(category) = category {
            Self::ensure_category_pickable(&mut tx, actor, account_id, category).await?;
        }
        let row = sqlx::query(
            "UPDATE transactions SET category_id = $1, category_source = $2 WHERE id = $3 \
             RETURNING id, account_id, booking_date, value_date, amount_minor, currency, label, \
             status, remote_id, occurrence_index, category_id, category_source",
        )
        .bind(category.map(|category| Self::id(category.as_u128())))
        .bind(category.map_or("none", |_| "manual").to_owned())
        .bind(Self::id(id.as_u128()))
        .fetch_one(&mut *tx)
        .await?;
        let updated = Self::decode_transaction(&row)?;
        tx.commit().await?;
        Ok(updated)
    }

    // --- Categorization rules -----------------------------------------

    async fn create_rule(
        &self,
        rule: NewCategorizationRule,
    ) -> Result<CategorizationRule, StoreError> {
        let created = CategorizationRule {
            id: RuleId::from_u128(new_id()),
            household_id: rule.household_id,
            scope: rule.scope,
            category: rule.category,
            terms: rule.terms,
            match_mode: rule.match_mode,
            priority: rule.priority,
        };
        let mut tx = self.begin_exclusive().await?;
        let result = sqlx::query(
            "INSERT INTO categorization_rules \
             (id, household_id, owner_user_id, account_id, category_id, terms, match_mode, \
              priority, created_at) \
             SELECT $1, $2, $3, $4, $5, $6, $7, $8, $9 FROM categories c \
             WHERE c.id = $5 AND c.household_id = $2 AND c.archived_at IS NULL \
               AND ($3 IS NULL OR EXISTS ( \
                     SELECT 1 FROM users u WHERE u.id = $3 AND u.household_id = $2)) \
               AND ($4 IS NULL OR EXISTS ( \
                     SELECT 1 FROM accounts a WHERE a.id = $4 AND a.household_id = $2))",
        )
        .bind(Self::id(created.id.as_u128()))
        .bind(Self::id(created.household_id.as_u128()))
        .bind(created.scope.owner().map(|owner| Self::id(owner.as_u128())))
        .bind(
            created
                .scope
                .account()
                .map(|account| Self::id(account.as_u128())),
        )
        .bind(Self::id(created.category.as_u128()))
        .bind(terms_to_text(&created.terms))
        .bind(created.match_mode.as_str().to_owned())
        .bind(i64::from(created.priority))
        .bind(Self::ts(now()))
        .execute(&mut *tx)
        .await?;
        if DB::rows_affected(&result) == 0 {
            return Err(StoreError::MissingReference);
        }
        tx.commit().await?;
        Ok(created)
    }

    async fn get_rule(&self, id: RuleId) -> Result<Option<CategorizationRule>, StoreError> {
        sqlx::query(select!(
            rule_columns,
            "FROM categorization_rules WHERE id = $1"
        ))
        .bind(Self::id(id.as_u128()))
        .fetch_optional(&self.reader)
        .await?
        .as_ref()
        .map(Self::decode_rule)
        .transpose()
    }

    async fn list_rules(
        &self,
        household_id: HouseholdId,
    ) -> Result<Vec<CategorizationRule>, StoreError> {
        sqlx::query(select!(
            rule_columns,
            "FROM categorization_rules WHERE household_id = $1 ORDER BY created_at, id"
        ))
        .bind(Self::id(household_id.as_u128()))
        .fetch_all(&self.reader)
        .await?
        .iter()
        .map(Self::decode_rule)
        .collect()
    }

    async fn update_rule(
        &self,
        id: RuleId,
        changes: RuleChanges,
    ) -> Result<CategorizationRule, StoreError> {
        let mut tx = self.begin_exclusive().await?;
        let row = sqlx::query(select!(
            rule_columns,
            "FROM categorization_rules WHERE id = $1"
        ))
        .bind(Self::id(id.as_u128()))
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(StoreError::NotFound)?;
        let current = Self::decode_rule(&row)?;
        let updated = CategorizationRule {
            category: changes.category.unwrap_or(current.category),
            terms: changes.terms.unwrap_or(current.terms),
            match_mode: changes.match_mode.unwrap_or(current.match_mode),
            priority: changes.priority.unwrap_or(current.priority),
            ..current
        };
        if updated.category != current.category {
            // A category of another household is invisible, exactly like a
            // missing one.
            let belongs = sqlx::query(
                "SELECT 1 AS ok FROM categories \
                     WHERE id = $1 AND household_id = $2 AND archived_at IS NULL",
            )
            .bind(Self::id(updated.category.as_u128()))
            .bind(Self::id(updated.household_id.as_u128()))
            .fetch_optional(&mut *tx)
            .await?;
            if belongs.is_none() {
                return Err(StoreError::MissingReference);
            }
        }
        sqlx::query(
            "UPDATE categorization_rules SET category_id = $1, terms = $2, match_mode = $3, \
             priority = $4 WHERE id = $5",
        )
        .bind(Self::id(updated.category.as_u128()))
        .bind(terms_to_text(&updated.terms))
        .bind(updated.match_mode.as_str().to_owned())
        .bind(i64::from(updated.priority))
        .bind(Self::id(updated.id.as_u128()))
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(updated)
    }

    async fn delete_rule(&self, id: RuleId) -> Result<bool, StoreError> {
        let result = sqlx::query("DELETE FROM categorization_rules WHERE id = $1")
            .bind(Self::id(id.as_u128()))
            .execute(&self.writer)
            .await?;
        Ok(DB::rows_affected(&result) > 0)
    }

    async fn apply_rule(
        &self,
        actor: UserId,
        rule_id: RuleId,
        transaction_ids: &[TransactionId],
    ) -> Result<u64, StoreError> {
        let mut tx = self.begin_exclusive().await?;
        let row = sqlx::query(select!(
            rule_columns,
            "FROM categorization_rules WHERE id = $1"
        ))
        .bind(Self::id(rule_id.as_u128()))
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(StoreError::NotFound)?;
        let rule = Self::decode_rule(&row)?;
        let mut changed = 0u64;
        for transaction_id in transaction_ids {
            // Re-read the row inside the transaction: between the preview and
            // now, the rule may have been edited, its account shared or made
            // private again, or the transaction categorized by hand. Every
            // check below runs against the committed state, so a stale id list
            // can never leak a personal category onto a shared account or
            // apply words the current rule no longer matches.
            let candidate = sqlx::query(
                "SELECT t.account_id AS account_id, t.label AS label, \
                        t.category_source AS category_source \
                 FROM transactions t JOIN accounts a ON a.id = t.account_id \
                 WHERE t.id = $1 AND a.household_id = $2",
            )
            .bind(Self::id(transaction_id.as_u128()))
            .bind(Self::id(rule.household_id.as_u128()))
            .fetch_optional(&mut *tx)
            .await?;
            let Some(candidate) = candidate else {
                continue;
            };
            let account_id = AccountId::from_u128(Self::get_id(&candidate, "account_id")?);
            let label: String = candidate.try_get("label")?;
            let source =
                category_source_from_text(&candidate.try_get::<String, _>("category_source")?)?;
            if source != CategorySource::None || !rule.matches(&label) {
                continue;
            }
            let access_rows = sqlx::query(
                "SELECT account_id, user_id, permission FROM account_access \
                 WHERE account_id = $1 ORDER BY user_id",
            )
            .bind(Self::id(account_id.as_u128()))
            .fetch_all(&mut *tx)
            .await?;
            let accesses: Vec<AccountAccess> = access_rows
                .iter()
                .map(Self::decode_access)
                .collect::<Result<_, _>>()?;
            let scope_allows = match rule.scope {
                RuleScope::Personal(owner) => {
                    matches!(accesses.as_slice(), [access] if access.user_id == owner)
                }
                RuleScope::Account(account) => account == account_id && accesses.len() > 1,
            };
            // A grant revoked between the preview and this write must stop the
            // application, not just hide the button.
            let actor_allows = permission_on(&accesses, actor, account_id)
                .is_some_and(|permission| permission.allows(Action::Recategorize));
            if !scope_allows || !actor_allows {
                continue;
            }
            let result = sqlx::query(
                "UPDATE transactions SET category_id = $1, category_source = $2 \
                 WHERE id = $3 AND category_source = $4",
            )
            .bind(Self::id(rule.category.as_u128()))
            .bind(category_source_to_text(CategorySource::Rule).to_owned())
            .bind(Self::id(transaction_id.as_u128()))
            .bind(category_source_to_text(CategorySource::None).to_owned())
            .execute(&mut *tx)
            .await?;
            changed += DB::rows_affected(&result);
        }
        tx.commit().await?;
        Ok(changed)
    }

    // --- Bank connections --------------------------------------------

    async fn create_connection(&self, connection: NewConnection) -> Result<Connection, StoreError> {
        let created = Connection {
            id: ConnectionId::from_u128(new_id()),
            household_id: connection.household_id,
            owner_user_id: connection.owner_user_id,
            connector_id: connection.connector_id,
        };
        // The owner must already belong to the household (the schema holds
        // the two references separately).
        let result = sqlx::query(
            "INSERT INTO bank_connections \
             (id, household_id, owner_user_id, connector_id, sealed_credentials, sealed_session, \
              created_at) \
             SELECT $1, $2, $3, $4, $5, $6, $7 FROM users u \
             WHERE u.id = $3 AND u.household_id = $2",
        )
        .bind(Self::id(created.id.as_u128()))
        .bind(Self::id(created.household_id.as_u128()))
        .bind(Self::id(created.owner_user_id.as_u128()))
        .bind(created.connector_id.clone())
        .bind(connection.sealed_credentials)
        .bind(connection.sealed_session)
        .bind(Self::ts(now()))
        .execute(&self.writer)
        .await?;
        if DB::rows_affected(&result) == 0 {
            return Err(StoreError::MissingReference);
        }
        Ok(created)
    }

    async fn get_connection(&self, id: ConnectionId) -> Result<Option<Connection>, StoreError> {
        sqlx::query(select!(
            connection_columns,
            "FROM bank_connections WHERE id = $1"
        ))
        .bind(Self::id(id.as_u128()))
        .fetch_optional(&self.reader)
        .await?
        .as_ref()
        .map(Self::decode_connection)
        .transpose()
    }

    async fn list_connections(
        &self,
        household_id: HouseholdId,
    ) -> Result<Vec<Connection>, StoreError> {
        sqlx::query(select!(
            connection_columns,
            "FROM bank_connections WHERE household_id = $1 ORDER BY created_at, id"
        ))
        .bind(Self::id(household_id.as_u128()))
        .fetch_all(&self.reader)
        .await?
        .iter()
        .map(Self::decode_connection)
        .collect()
    }

    async fn connection_secrets(
        &self,
        id: ConnectionId,
    ) -> Result<Option<ConnectionSecrets>, StoreError> {
        let row = sqlx::query(
            "SELECT sealed_credentials, sealed_session, sealed_relogin \
             FROM bank_connections WHERE id = $1",
        )
        .bind(Self::id(id.as_u128()))
        .fetch_optional(&self.reader)
        .await?;
        row.map(|row| {
            Ok(ConnectionSecrets {
                sealed_credentials: row.try_get("sealed_credentials")?,
                sealed_session: row.try_get("sealed_session")?,
                sealed_relogin: row.try_get("sealed_relogin")?,
            })
        })
        .transpose()
    }

    async fn set_connection_session(
        &self,
        id: ConnectionId,
        sealed_session: Option<String>,
    ) -> Result<bool, StoreError> {
        let result = sqlx::query("UPDATE bank_connections SET sealed_session = $1 WHERE id = $2")
            .bind(sealed_session)
            .bind(Self::id(id.as_u128()))
            .execute(&self.writer)
            .await?;
        Ok(DB::rows_affected(&result) > 0)
    }

    async fn set_connection_credentials(
        &self,
        id: ConnectionId,
        sealed_credentials: String,
    ) -> Result<bool, StoreError> {
        // The re-login secret was copied from the old credential: erase it
        // in the same write (ADR-0005 § 4).
        let result = sqlx::query(
            "UPDATE bank_connections SET sealed_credentials = $1, sealed_relogin = NULL \
             WHERE id = $2",
        )
        .bind(sealed_credentials)
        .bind(Self::id(id.as_u128()))
        .execute(&self.writer)
        .await?;
        Ok(DB::rows_affected(&result) > 0)
    }

    async fn set_connection_relogin(
        &self,
        id: ConnectionId,
        sealed_relogin: Option<String>,
    ) -> Result<bool, StoreError> {
        let result = sqlx::query("UPDATE bank_connections SET sealed_relogin = $1 WHERE id = $2")
            .bind(sealed_relogin)
            .bind(Self::id(id.as_u128()))
            .execute(&self.writer)
            .await?;
        Ok(DB::rows_affected(&result) > 0)
    }

    async fn delete_connection(&self, owner: UserId, id: ConnectionId) -> Result<bool, StoreError> {
        let result =
            sqlx::query("DELETE FROM bank_connections WHERE id = $1 AND owner_user_id = $2")
                .bind(Self::id(id.as_u128()))
                .bind(Self::id(owner.as_u128()))
                .execute(&self.writer)
                .await?;
        Ok(DB::rows_affected(&result) > 0)
    }

    async fn set_connection_consent_expiry(
        &self,
        id: ConnectionId,
        valid_until: Option<Timestamp>,
    ) -> Result<bool, StoreError> {
        let result =
            sqlx::query("UPDATE bank_connections SET consent_valid_until = $1 WHERE id = $2")
                .bind(valid_until.map(Self::ts))
                .bind(Self::id(id.as_u128()))
                .execute(&self.writer)
                .await?;
        Ok(DB::rows_affected(&result) > 0)
    }

    async fn connection_source_state(
        &self,
        id: ConnectionId,
    ) -> Result<Option<ConnectionSourceState>, StoreError> {
        let row = sqlx::query(
            "SELECT sync_source, direct_broken_since, proposal_dismissed \
             FROM bank_connections WHERE id = $1",
        )
        .bind(Self::id(id.as_u128()))
        .fetch_optional(&self.reader)
        .await?;
        row.map(|row| {
            Ok(ConnectionSourceState {
                source: sync_source_from_text(&row.try_get::<String, _>("sync_source")?)?,
                direct_broken_since: Self::get_opt_ts(&row, "direct_broken_since")?,
                proposal_dismissed: row.try_get::<i64, _>("proposal_dismissed")? != 0,
            })
        })
        .transpose()
    }

    async fn set_connection_source(
        &self,
        id: ConnectionId,
        source: SyncSourceKind,
    ) -> Result<bool, StoreError> {
        // Leaving the direct source erases the re-login secret in the same
        // write (ADR-0005 § 4): its scheduled syncs stop.
        let result = sqlx::query(
            "UPDATE bank_connections SET sync_source = $1, \
             sealed_relogin = CASE WHEN $1 = 'direct' THEN sealed_relogin ELSE NULL END \
             WHERE id = $2",
        )
        .bind(sync_source_to_text(source).to_owned())
        .bind(Self::id(id.as_u128()))
        .execute(&self.writer)
        .await?;
        Ok(DB::rows_affected(&result) > 0)
    }

    async fn set_direct_broken_since(
        &self,
        id: ConnectionId,
        since: Option<Timestamp>,
    ) -> Result<bool, StoreError> {
        let result = sqlx::query(
            "UPDATE bank_connections SET direct_broken_since = $1, proposal_dismissed = 0 \
             WHERE id = $2",
        )
        .bind(since.map(Self::ts))
        .bind(Self::id(id.as_u128()))
        .execute(&self.writer)
        .await?;
        Ok(DB::rows_affected(&result) > 0)
    }

    async fn dismiss_source_proposal(&self, id: ConnectionId) -> Result<bool, StoreError> {
        let result = sqlx::query(
            "UPDATE bank_connections SET proposal_dismissed = 1 \
             WHERE id = $1 AND direct_broken_since IS NOT NULL",
        )
        .bind(Self::id(id.as_u128()))
        .execute(&self.writer)
        .await?;
        Ok(DB::rows_affected(&result) > 0)
    }

    async fn connection_consent_expiry(
        &self,
        id: ConnectionId,
    ) -> Result<Option<Timestamp>, StoreError> {
        let row = sqlx::query("SELECT consent_valid_until FROM bank_connections WHERE id = $1")
            .bind(Self::id(id.as_u128()))
            .fetch_optional(&self.reader)
            .await?;
        match row {
            Some(row) => Self::get_opt_ts(&row, "consent_valid_until"),
            None => Ok(None),
        }
    }

    async fn connection_application(
        &self,
        id: ConnectionId,
    ) -> Result<Option<BankApplicationId>, StoreError> {
        let row = sqlx::query("SELECT application_id FROM bank_connections WHERE id = $1")
            .bind(Self::id(id.as_u128()))
            .fetch_optional(&self.reader)
            .await?;
        match row {
            Some(row) => {
                Ok(Self::get_opt_id(&row, "application_id")?.map(BankApplicationId::from_u128))
            }
            None => Ok(None),
        }
    }

    async fn set_connection_application(
        &self,
        id: ConnectionId,
        application: Option<BankApplicationId>,
    ) -> Result<bool, StoreError> {
        let result = sqlx::query("UPDATE bank_connections SET application_id = $1 WHERE id = $2")
            .bind(application.map(|application| Self::id(application.as_u128())))
            .bind(Self::id(id.as_u128()))
            .execute(&self.writer)
            .await?;
        Ok(DB::rows_affected(&result) > 0)
    }

    // --- Bank applications -------------------------------------------

    async fn create_bank_application(
        &self,
        application: NewBankApplication,
    ) -> Result<BankApplication, StoreError> {
        let created = BankApplication {
            id: BankApplicationId::from_u128(new_id()),
            household_id: application.household_id,
            owner_user_id: application.owner_user_id,
            connector_id: application.connector_id,
            name: application.name,
            created_at: now(),
        };
        // The owner must already belong to the household (the schema holds
        // the two references separately).
        let result = sqlx::query(
            "INSERT INTO bank_applications \
             (id, household_id, owner_user_id, connector_id, name, sealed_credentials, created_at) \
             SELECT $1, $2, $3, $4, $5, $6, $7 FROM users u \
             WHERE u.id = $3 AND u.household_id = $2",
        )
        .bind(Self::id(created.id.as_u128()))
        .bind(Self::id(created.household_id.as_u128()))
        .bind(Self::id(created.owner_user_id.as_u128()))
        .bind(created.connector_id.clone())
        .bind(created.name.clone())
        .bind(application.sealed_credentials)
        .bind(Self::ts(created.created_at))
        .execute(&self.writer)
        .await?;
        if DB::rows_affected(&result) == 0 {
            return Err(StoreError::MissingReference);
        }
        Ok(created)
    }

    async fn get_bank_application(
        &self,
        id: BankApplicationId,
    ) -> Result<Option<BankApplication>, StoreError> {
        sqlx::query(select!(
            bank_application_columns,
            "FROM bank_applications WHERE id = $1"
        ))
        .bind(Self::id(id.as_u128()))
        .fetch_optional(&self.reader)
        .await?
        .as_ref()
        .map(Self::decode_bank_application)
        .transpose()
    }

    async fn list_bank_applications(
        &self,
        household_id: HouseholdId,
        owner_user_id: UserId,
    ) -> Result<Vec<BankApplication>, StoreError> {
        sqlx::query(select!(
            bank_application_columns,
            "FROM bank_applications WHERE household_id = $1 AND owner_user_id = $2 \
             ORDER BY created_at, id"
        ))
        .bind(Self::id(household_id.as_u128()))
        .bind(Self::id(owner_user_id.as_u128()))
        .fetch_all(&self.reader)
        .await?
        .iter()
        .map(Self::decode_bank_application)
        .collect()
    }

    async fn bank_application_secrets(
        &self,
        id: BankApplicationId,
    ) -> Result<Option<BankApplicationSecrets>, StoreError> {
        let row = sqlx::query("SELECT sealed_credentials FROM bank_applications WHERE id = $1")
            .bind(Self::id(id.as_u128()))
            .fetch_optional(&self.reader)
            .await?;
        row.map(|row| {
            Ok(BankApplicationSecrets {
                sealed_credentials: row.try_get("sealed_credentials")?,
            })
        })
        .transpose()
    }

    async fn set_bank_application_credentials(
        &self,
        id: BankApplicationId,
        sealed_credentials: String,
    ) -> Result<bool, StoreError> {
        let result =
            sqlx::query("UPDATE bank_applications SET sealed_credentials = $1 WHERE id = $2")
                .bind(sealed_credentials)
                .bind(Self::id(id.as_u128()))
                .execute(&self.writer)
                .await?;
        Ok(DB::rows_affected(&result) > 0)
    }

    async fn delete_bank_application(
        &self,
        owner: UserId,
        id: BankApplicationId,
    ) -> Result<bool, StoreError> {
        let result = sqlx::query(
            "DELETE FROM bank_applications WHERE id = $1 AND owner_user_id = $2 \
             AND NOT EXISTS (SELECT 1 FROM bank_connections WHERE application_id = $1)",
        )
        .bind(Self::id(id.as_u128()))
        .bind(Self::id(owner.as_u128()))
        .execute(&self.writer)
        .await?;
        Ok(DB::rows_affected(&result) > 0)
    }

    async fn connections_for_application(
        &self,
        application: BankApplicationId,
    ) -> Result<Vec<Connection>, StoreError> {
        sqlx::query(select!(
            connection_columns,
            "FROM bank_connections WHERE application_id = $1 ORDER BY created_at, id"
        ))
        .bind(Self::id(application.as_u128()))
        .fetch_all(&self.reader)
        .await?
        .iter()
        .map(Self::decode_connection)
        .collect()
    }

    // --- Account sources ---------------------------------------------

    async fn upsert_account_source(
        &self,
        source: NewAccountSource,
    ) -> Result<AccountSource, StoreError> {
        let mut tx = self.begin_exclusive().await?;
        let stored = Self::put_account_source(&mut tx, source).await?;
        tx.commit().await?;
        Ok(stored)
    }

    async fn list_connection_sources(
        &self,
        connection_id: ConnectionId,
    ) -> Result<Vec<AccountSource>, StoreError> {
        sqlx::query(select!(
            account_source_columns,
            "FROM account_sources WHERE connection_id = $1 ORDER BY id"
        ))
        .bind(Self::id(connection_id.as_u128()))
        .fetch_all(&self.reader)
        .await?
        .iter()
        .map(Self::decode_account_source)
        .collect()
    }

    async fn list_account_sources(
        &self,
        account_id: AccountId,
    ) -> Result<Vec<AccountSource>, StoreError> {
        sqlx::query(select!(
            account_source_columns,
            "FROM account_sources WHERE account_id = $1 ORDER BY id"
        ))
        .bind(Self::id(account_id.as_u128()))
        .fetch_all(&self.reader)
        .await?
        .iter()
        .map(Self::decode_account_source)
        .collect()
    }

    async fn account_by_identity(
        &self,
        household_id: HouseholdId,
        owner_user_id: UserId,
        connector_id: &str,
        remote_account_id: &str,
    ) -> Result<Option<AccountId>, StoreError> {
        let row = sqlx::query(
            "SELECT account_id FROM account_identities \
             WHERE household_id = $1 AND owner_user_id = $2 AND connector_id = $3 \
               AND remote_account_id = $4",
        )
        .bind(Self::id(household_id.as_u128()))
        .bind(Self::id(owner_user_id.as_u128()))
        .bind(connector_id.to_owned())
        .bind(remote_account_id.to_owned())
        .fetch_optional(&self.reader)
        .await?;
        row.map(|row| Self::get_id(&row, "account_id").map(AccountId::from_u128))
            .transpose()
    }

    async fn bind_account_identity(
        &self,
        household_id: HouseholdId,
        owner_user_id: UserId,
        connector_id: &str,
        remote_account_id: &str,
        account_id: AccountId,
    ) -> Result<AccountId, StoreError> {
        // First writer wins: two connections of the same login syncing at once
        // must converge on one account, never on two.
        let mut tx = self.begin_exclusive().await?;
        sqlx::query(
            "INSERT INTO account_identities \
             (household_id, owner_user_id, connector_id, remote_account_id, account_id) \
             VALUES ($1, $2, $3, $4, $5) \
             ON CONFLICT (household_id, owner_user_id, connector_id, remote_account_id) \
             DO NOTHING",
        )
        .bind(Self::id(household_id.as_u128()))
        .bind(Self::id(owner_user_id.as_u128()))
        .bind(connector_id.to_owned())
        .bind(remote_account_id.to_owned())
        .bind(Self::id(account_id.as_u128()))
        .execute(&mut *tx)
        .await?;
        let row = sqlx::query(
            "SELECT account_id FROM account_identities \
             WHERE household_id = $1 AND owner_user_id = $2 AND connector_id = $3 \
               AND remote_account_id = $4",
        )
        .bind(Self::id(household_id.as_u128()))
        .bind(Self::id(owner_user_id.as_u128()))
        .bind(connector_id.to_owned())
        .bind(remote_account_id.to_owned())
        .fetch_one(&mut *tx)
        .await?;
        let bound = AccountId::from_u128(Self::get_id(&row, "account_id")?);
        tx.commit().await?;
        Ok(bound)
    }

    async fn connection_source(
        &self,
        connection_id: ConnectionId,
        remote_account_id: &str,
    ) -> Result<Option<AccountSource>, StoreError> {
        let row = sqlx::query(select!(
            account_source_columns,
            "FROM account_sources WHERE connection_id = $1 AND remote_account_id = $2"
        ))
        .bind(Self::id(connection_id.as_u128()))
        .bind(remote_account_id.to_owned())
        .fetch_optional(&self.reader)
        .await?;
        row.as_ref().map(Self::decode_account_source).transpose()
    }

    async fn connection_source_account(
        &self,
        connection_id: ConnectionId,
        remote_account_id: &str,
    ) -> Result<Option<AccountId>, StoreError> {
        Ok(self
            .connection_source(connection_id, remote_account_id)
            .await?
            .map(|source| source.account_id))
    }

    // --- Account claims ---------------------------------------------

    async fn create_account_claim(
        &self,
        claim: NewAccountClaim,
    ) -> Result<AccountClaim, StoreError> {
        let iban = normalize_iban(&claim.iban);
        if iban.is_empty() {
            return Err(StoreError::InvalidIngestion("claim iban"));
        }
        let mut tx = self.begin_exclusive().await?;
        if let Some(target) = claim.target_account_id {
            let exists: i64 = sqlx::query(
                "SELECT COUNT(*) AS n FROM accounts WHERE id = $1 AND household_id = $2",
            )
            .bind(Self::id(target.as_u128()))
            .bind(Self::id(claim.household_id.as_u128()))
            .fetch_one(&mut *tx)
            .await?
            .try_get("n")?;
            if exists == 0 {
                return Err(StoreError::MissingReference);
            }
        }
        sqlx::query(
            "INSERT INTO account_claims \
             (id, household_id, iban, requester_user_id, target_account_id, status, created_at) \
             SELECT $1, u.household_id, $3, u.id, $4, $5, $6 FROM users u \
             WHERE u.id = $2 AND u.household_id = $7 \
             ON CONFLICT (household_id, iban, requester_user_id) DO NOTHING",
        )
        .bind(Self::id(new_id()))
        .bind(Self::id(claim.requester_user_id.as_u128()))
        .bind(iban.clone())
        .bind(claim.target_account_id.map(|id| Self::id(id.as_u128())))
        .bind(claim_status_to_text(ClaimStatus::Pending).to_owned())
        .bind(Self::ts(now()))
        .bind(Self::id(claim.household_id.as_u128()))
        .execute(&mut *tx)
        .await?;
        let row = sqlx::query(select!(
            account_claim_columns,
            "FROM account_claims WHERE household_id = $1 AND iban = $2 AND requester_user_id = $3"
        ))
        .bind(Self::id(claim.household_id.as_u128()))
        .bind(iban)
        .bind(Self::id(claim.requester_user_id.as_u128()))
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(StoreError::MissingReference)?;
        let stored = Self::decode_account_claim(&row)?;
        tx.commit().await?;
        Ok(stored)
    }

    async fn get_account_claim(
        &self,
        id: AccountClaimId,
    ) -> Result<Option<AccountClaim>, StoreError> {
        sqlx::query(select!(
            account_claim_columns,
            "FROM account_claims WHERE id = $1"
        ))
        .bind(Self::id(id.as_u128()))
        .fetch_optional(&self.reader)
        .await?
        .as_ref()
        .map(Self::decode_account_claim)
        .transpose()
    }

    async fn account_claim_for_iban(
        &self,
        household_id: HouseholdId,
        iban: &str,
        requester_user_id: UserId,
    ) -> Result<Option<AccountClaim>, StoreError> {
        sqlx::query(select!(
            account_claim_columns,
            "FROM account_claims WHERE household_id = $1 AND iban = $2 AND requester_user_id = $3"
        ))
        .bind(Self::id(household_id.as_u128()))
        .bind(normalize_iban(iban))
        .bind(Self::id(requester_user_id.as_u128()))
        .fetch_optional(&self.reader)
        .await?
        .as_ref()
        .map(Self::decode_account_claim)
        .transpose()
    }

    async fn list_account_claims_for_requester(
        &self,
        household_id: HouseholdId,
        requester_user_id: UserId,
    ) -> Result<Vec<AccountClaim>, StoreError> {
        sqlx::query(select!(
            account_claim_columns,
            "FROM account_claims WHERE household_id = $1 AND requester_user_id = $2 \
             ORDER BY created_at, id"
        ))
        .bind(Self::id(household_id.as_u128()))
        .bind(Self::id(requester_user_id.as_u128()))
        .fetch_all(&self.reader)
        .await?
        .iter()
        .map(Self::decode_account_claim)
        .collect()
    }

    async fn list_account_claims_for_owner(
        &self,
        household_id: HouseholdId,
        owner_user_id: UserId,
    ) -> Result<Vec<AccountClaim>, StoreError> {
        sqlx::query(
            "SELECT c.id, c.household_id, c.iban, c.requester_user_id, c.target_account_id, \
             c.status, c.created_at, c.decided_at FROM account_claims c \
             JOIN account_access aa ON aa.account_id = c.target_account_id \
             WHERE c.household_id = $1 AND aa.user_id = $2 AND aa.permission = $3 \
             ORDER BY c.created_at, c.id",
        )
        .bind(Self::id(household_id.as_u128()))
        .bind(Self::id(owner_user_id.as_u128()))
        .bind(permission_to_text(Permission::Owner).to_owned())
        .fetch_all(&self.reader)
        .await?
        .iter()
        .map(Self::decode_account_claim)
        .collect()
    }

    async fn accounts_with_iban(
        &self,
        household_id: HouseholdId,
        iban: &str,
    ) -> Result<Vec<AccountId>, StoreError> {
        let iban = normalize_iban(iban);
        if iban.is_empty() {
            return Ok(Vec::new());
        }
        sqlx::query(
            "SELECT id FROM accounts WHERE household_id = $1 AND iban_normalized = $2 \
             ORDER BY created_at, id",
        )
        .bind(Self::id(household_id.as_u128()))
        .bind(iban)
        .fetch_all(&self.reader)
        .await?
        .iter()
        .map(|row| Ok(AccountId::from_u128(Self::get_id(row, "id")?)))
        .collect()
    }

    async fn record_account_claim(
        &self,
        claim: NewAccountClaim,
        connection_id: ConnectionId,
        remote_account_id: &str,
        now: Timestamp,
    ) -> Result<ClaimDisposition, StoreError> {
        let iban = normalize_iban(&claim.iban);
        if iban.is_empty() {
            return Err(StoreError::InvalidIngestion("claim iban"));
        }
        let Some(target) = claim.target_account_id else {
            return Err(StoreError::MissingReference);
        };
        let mut tx = self.begin_exclusive().await?;
        let target_exists: i64 =
            sqlx::query("SELECT COUNT(*) AS n FROM accounts WHERE id = $1 AND household_id = $2")
                .bind(Self::id(target.as_u128()))
                .bind(Self::id(claim.household_id.as_u128()))
                .fetch_one(&mut *tx)
                .await?
                .try_get("n")?;
        if target_exists == 0 {
            return Err(StoreError::MissingReference);
        }

        let existing = Self::select_account_claim_by_key(
            &mut tx,
            claim.household_id,
            &iban,
            claim.requester_user_id,
        )
        .await?;
        let (disposition, state) = match existing {
            Some(existing) => match existing.status {
                ClaimStatus::Refused => {
                    tx.commit().await?;
                    return Ok(ClaimDisposition::Refused);
                }
                ClaimStatus::Accepted => (ClaimDisposition::Active, SourceState::Active),
                ClaimStatus::Pending => {
                    if existing.target_account_id != Some(target) {
                        sqlx::query(
                            "UPDATE account_claims SET target_account_id = $2 WHERE id = $1",
                        )
                        .bind(Self::id(existing.id.as_u128()))
                        .bind(Self::id(target.as_u128()))
                        .execute(&mut *tx)
                        .await?;
                    }
                    (ClaimDisposition::Pending, SourceState::PendingClaim)
                }
                ClaimStatus::Cancelled => {
                    // The account it was about is gone: this is a new one
                    // with the same IBAN, so ask the owner again.
                    sqlx::query(
                        "UPDATE account_claims SET status = $2, target_account_id = $3, \
                         decided_at = NULL WHERE id = $1",
                    )
                    .bind(Self::id(existing.id.as_u128()))
                    .bind(claim_status_to_text(ClaimStatus::Pending).to_owned())
                    .bind(Self::id(target.as_u128()))
                    .execute(&mut *tx)
                    .await?;
                    (ClaimDisposition::Pending, SourceState::PendingClaim)
                }
            },
            None => {
                sqlx::query(
                    "INSERT INTO account_claims \
                     (id, household_id, iban, requester_user_id, target_account_id, status, \
                      created_at) \
                     VALUES ($1, $2, $3, $4, $5, $6, $7)",
                )
                .bind(Self::id(new_id()))
                .bind(Self::id(claim.household_id.as_u128()))
                .bind(iban.clone())
                .bind(Self::id(claim.requester_user_id.as_u128()))
                .bind(Self::id(target.as_u128()))
                .bind(claim_status_to_text(ClaimStatus::Pending).to_owned())
                .bind(Self::ts(now))
                .execute(&mut *tx)
                .await?;
                (ClaimDisposition::Pending, SourceState::PendingClaim)
            }
        };
        Self::put_account_source(
            &mut tx,
            NewAccountSource {
                account_id: target,
                connection_id,
                remote_account_id: remote_account_id.to_owned(),
                authoritative: false,
                state,
            },
        )
        .await?;
        tx.commit().await?;
        Ok(disposition)
    }

    async fn refuse_account_claim(
        &self,
        actor: UserId,
        id: AccountClaimId,
        now: Timestamp,
    ) -> Result<bool, StoreError> {
        let mut tx = self.begin_exclusive().await?;
        let claim = Self::select_account_claim(&mut tx, id)
            .await?
            .ok_or(StoreError::NotFound)?;
        let target = claim.target_account_id.ok_or(StoreError::NotFound)?;
        Self::ensure_actor_allows(&mut tx, actor, target, Action::Share).await?;
        match claim.status {
            ClaimStatus::Refused => return Ok(false),
            ClaimStatus::Accepted => return Err(StoreError::Conflict),
            ClaimStatus::Cancelled => return Err(StoreError::NotFound),
            ClaimStatus::Pending => {}
        }
        let result = sqlx::query(
            "UPDATE account_claims SET status = $2, decided_at = $3 \
             WHERE id = $1 AND status = $4",
        )
        .bind(Self::id(id.as_u128()))
        .bind(claim_status_to_text(ClaimStatus::Refused).to_owned())
        .bind(Self::ts(now))
        .bind(claim_status_to_text(ClaimStatus::Pending).to_owned())
        .execute(&mut *tx)
        .await?;
        if DB::rows_affected(&result) == 0 {
            return Err(StoreError::Conflict);
        }
        tx.commit().await?;
        Ok(true)
    }

    async fn accept_account_claim(
        &self,
        actor: UserId,
        id: AccountClaimId,
        permission: Permission,
        now: Timestamp,
    ) -> Result<bool, StoreError> {
        let mut tx = self.begin_exclusive().await?;
        let claim = Self::select_account_claim(&mut tx, id)
            .await?
            .ok_or(StoreError::NotFound)?;
        let target = claim.target_account_id.ok_or(StoreError::NotFound)?;
        Self::ensure_actor_allows(&mut tx, actor, target, Action::Share).await?;
        match claim.status {
            ClaimStatus::Accepted => return Ok(false),
            ClaimStatus::Refused => return Err(StoreError::Conflict),
            ClaimStatus::Cancelled => return Err(StoreError::NotFound),
            ClaimStatus::Pending => {}
        }
        // Accepting never downgrades a stronger grant the requester already
        // holds (a plain share may, explicitly).
        let current: Option<Permission> = sqlx::query(
            "SELECT permission FROM account_access WHERE account_id = $1 AND user_id = $2",
        )
        .bind(Self::id(target.as_u128()))
        .bind(Self::id(claim.requester_user_id.as_u128()))
        .fetch_optional(&mut *tx)
        .await?
        .as_ref()
        .map(|row| permission_from_text(&row.try_get::<String, _>("permission")?))
        .transpose()?;
        let effective = current
            .map(|held| held.max(permission))
            .unwrap_or(permission);
        if !Self::insert_access(&mut *tx, target, claim.requester_user_id, effective).await? {
            return Err(StoreError::MissingReference);
        }
        Self::ensure_owner_left(&mut tx, target).await?;
        Self::activate_pending_sources(&mut *tx, target, claim.requester_user_id).await?;
        let result = sqlx::query(
            "UPDATE account_claims SET status = $2, decided_at = $3 \
             WHERE id = $1 AND status = $4",
        )
        .bind(Self::id(id.as_u128()))
        .bind(claim_status_to_text(ClaimStatus::Accepted).to_owned())
        .bind(Self::ts(now))
        .bind(claim_status_to_text(ClaimStatus::Pending).to_owned())
        .execute(&mut *tx)
        .await?;
        if DB::rows_affected(&result) == 0 {
            return Err(StoreError::Conflict);
        }
        tx.commit().await?;
        Ok(true)
    }

    // --- Sync jobs and schedules -------------------------------------

    async fn ensure_sync_job(&self, job: NewSyncJob) -> Result<SyncJob, StoreError> {
        let mut tx = self.begin_exclusive().await?;
        sqlx::query(
            "INSERT INTO sync_jobs \
             (id, connection_id, household_id, requested_by, trigger_kind, status, attempts, \
              fencing_token, created_at, updated_at) \
             VALUES ($1, $2, $3, $4, $5, $6, 0, 0, $7, $7) \
             ON CONFLICT DO NOTHING",
        )
        .bind(Self::id(new_id()))
        .bind(Self::id(job.connection_id.as_u128()))
        .bind(Self::id(job.household_id.as_u128()))
        .bind(job.requested_by.map(|id| Self::id(id.as_u128())))
        .bind(trigger_kind_to_text(job.trigger).to_owned())
        .bind(job_status_to_text(SyncJobStatus::Queued).to_owned())
        .bind(Self::ts(now()))
        .execute(&mut *tx)
        .await?;
        let stored = Self::select_active_job(&mut tx, job.connection_id).await?;
        tx.commit().await?;
        stored.ok_or(StoreError::Conflict)
    }

    async fn get_sync_job(&self, id: SyncJobId) -> Result<Option<SyncJob>, StoreError> {
        sqlx::query(select!(sync_job_columns, "FROM sync_jobs WHERE id = $1"))
            .bind(Self::id(id.as_u128()))
            .fetch_optional(&self.reader)
            .await?
            .as_ref()
            .map(Self::decode_sync_job)
            .transpose()
    }

    async fn active_sync_job(
        &self,
        connection_id: ConnectionId,
    ) -> Result<Option<SyncJob>, StoreError> {
        let row = sqlx::query(active_job_select!())
            .bind(Self::id(connection_id.as_u128()))
            .fetch_optional(&self.reader)
            .await?;
        row.as_ref().map(Self::decode_sync_job).transpose()
    }

    async fn latest_sync_job(
        &self,
        connection_id: ConnectionId,
    ) -> Result<Option<SyncJob>, StoreError> {
        sqlx::query(select!(
            sync_job_columns,
            "FROM sync_jobs WHERE connection_id = $1 ORDER BY created_at DESC, id DESC LIMIT 1"
        ))
        .bind(Self::id(connection_id.as_u128()))
        .fetch_optional(&self.reader)
        .await?
        .as_ref()
        .map(Self::decode_sync_job)
        .transpose()
    }

    async fn claim_due_sync_job(
        &self,
        worker: &str,
        now: Timestamp,
        lease_until: Timestamp,
    ) -> Result<Option<SyncJobLease>, StoreError> {
        let mut tx = self.begin_exclusive().await?;
        let row = sqlx::query(claimable_job_select!())
            .bind(Self::ts(now))
            .fetch_optional(&mut *tx)
            .await?;
        let Some(row) = row else {
            tx.commit().await?;
            return Ok(None);
        };
        let id = Self::get_id(&row, "id")?;
        sqlx::query(
            "UPDATE sync_jobs SET status = $1, worker = $2, \
             fencing_token = fencing_token + 1, lease_expires_at = $3, \
             attempts = attempts + 1, updated_at = $4 \
             WHERE id = $5",
        )
        .bind(job_status_to_text(SyncJobStatus::Running).to_owned())
        .bind(worker.to_owned())
        .bind(Self::ts(lease_until))
        .bind(Self::ts(now))
        .bind(Self::id(id))
        .execute(&mut *tx)
        .await?;
        let row = sqlx::query(select!(
            sync_job_columns,
            ", fencing_token FROM sync_jobs WHERE id = $1"
        ))
        .bind(Self::id(id))
        .fetch_one(&mut *tx)
        .await?;
        let claimed = Self::decode_sync_job(&row)?;
        let token = u64::try_from(row.try_get::<i64, _>("fencing_token")?)
            .map_err(|_| StoreError::Corrupt("fencing token"))?;
        tx.commit().await?;
        Ok(Some(SyncJobLease {
            job: claimed,
            worker: worker.to_owned(),
            token,
        }))
    }

    async fn renew_sync_job_lease(
        &self,
        lease: &SyncJobLease,
        lease_until: Timestamp,
    ) -> Result<bool, StoreError> {
        let result = sqlx::query(
            "UPDATE sync_jobs SET lease_expires_at = $1, updated_at = $2 \
             WHERE id = $3 AND fencing_token = $4 AND worker = $5 AND status = $6",
        )
        .bind(Self::ts(lease_until))
        .bind(Self::ts(now()))
        .bind(Self::id(lease.job.id.as_u128()))
        .bind(i64::try_from(lease.token).map_err(|_| StoreError::Corrupt("fencing token"))?)
        .bind(lease.worker.clone())
        .bind(job_status_to_text(SyncJobStatus::Running).to_owned())
        .execute(&self.writer)
        .await?;
        Ok(DB::rows_affected(&result) > 0)
    }

    async fn mark_sync_job_relogin(
        &self,
        lease: &SyncJobLease,
        marker: ReloginMarker,
    ) -> Result<bool, StoreError> {
        // `Sent` needs no marker yet, `Accepted` needs `Sent`: a marker never
        // goes back, so a job never sends the password twice.
        let sql = match marker {
            ReloginMarker::Sent => {
                "UPDATE sync_jobs SET relogin_marker = $1, updated_at = $2 \
                 WHERE id = $3 AND fencing_token = $4 AND worker = $5 AND status = $6 \
                 AND relogin_marker IS NULL"
            }
            ReloginMarker::Accepted => {
                "UPDATE sync_jobs SET relogin_marker = $1, updated_at = $2 \
                 WHERE id = $3 AND fencing_token = $4 AND worker = $5 AND status = $6 \
                 AND relogin_marker = 'sent'"
            }
        };
        let result = sqlx::query(sql)
            .bind(relogin_marker_to_text(marker).to_owned())
            .bind(Self::ts(now()))
            .bind(Self::id(lease.job.id.as_u128()))
            .bind(i64::try_from(lease.token).map_err(|_| StoreError::Corrupt("fencing token"))?)
            .bind(lease.worker.clone())
            .bind(job_status_to_text(SyncJobStatus::Running).to_owned())
            .execute(&self.writer)
            .await?;
        Ok(DB::rows_affected(&result) > 0)
    }

    async fn finish_sync_job(
        &self,
        lease: &SyncJobLease,
        outcome: SyncJobOutcome,
        now: Timestamp,
    ) -> Result<bool, StoreError> {
        let (status, next_attempt_at, finished_at) = match outcome {
            SyncJobOutcome::Succeeded => (SyncJobStatus::Succeeded, None, Some(Self::ts(now))),
            SyncJobOutcome::Failed => (SyncJobStatus::Failed, None, Some(Self::ts(now))),
            SyncJobOutcome::NeedsUserAction => (SyncJobStatus::NeedsUserAction, None, None),
            SyncJobOutcome::Retry { at } => (SyncJobStatus::Queued, Some(Self::ts(at)), None),
        };
        let result = sqlx::query(
            "UPDATE sync_jobs SET status = $1, next_attempt_at = $2, lease_expires_at = NULL, \
             worker = NULL, finished_at = $3, updated_at = $4 \
             WHERE id = $5 AND fencing_token = $6 AND worker = $7",
        )
        .bind(job_status_to_text(status).to_owned())
        .bind(next_attempt_at)
        .bind(finished_at)
        .bind(Self::ts(now))
        .bind(Self::id(lease.job.id.as_u128()))
        .bind(i64::try_from(lease.token).map_err(|_| StoreError::Corrupt("fencing token"))?)
        .bind(lease.worker.clone())
        .execute(&self.writer)
        .await?;
        Ok(DB::rows_affected(&result) > 0)
    }

    async fn resume_sync_job(
        &self,
        actor: UserId,
        connection_id: ConnectionId,
        now: Timestamp,
    ) -> Result<SyncJob, StoreError> {
        let mut tx = self.begin_exclusive().await?;
        let owner = sqlx::query("SELECT owner_user_id FROM bank_connections WHERE id = $1")
            .bind(Self::id(connection_id.as_u128()))
            .fetch_optional(&mut *tx)
            .await?;
        let Some(owner) = owner else {
            return Err(StoreError::NotFound);
        };
        if UserId::from_u128(Self::get_id(&owner, "owner_user_id")?) != actor {
            return Err(StoreError::NotFound);
        }
        let result = sqlx::query(
            "UPDATE sync_jobs SET status = $1, trigger_kind = $2, requested_by = $3, \
             next_attempt_at = NULL, attempts = 0, updated_at = $4 \
             WHERE connection_id = $5 AND status IN ($6, $7)",
        )
        .bind(job_status_to_text(SyncJobStatus::Queued).to_owned())
        .bind(trigger_kind_to_text(SyncTriggerKind::UserInteractive).to_owned())
        .bind(Self::id(actor.as_u128()))
        .bind(Self::ts(now))
        .bind(Self::id(connection_id.as_u128()))
        .bind(job_status_to_text(SyncJobStatus::NeedsUserAction).to_owned())
        .bind(job_status_to_text(SyncJobStatus::Queued).to_owned())
        .execute(&mut *tx)
        .await?;
        if DB::rows_affected(&result) == 0 {
            return Err(StoreError::Conflict);
        }
        let stored = Self::select_active_job(&mut tx, connection_id).await?;
        tx.commit().await?;
        stored.ok_or(StoreError::Conflict)
    }

    async fn set_sync_schedule(&self, schedule: SyncSchedule) -> Result<SyncSchedule, StoreError> {
        sqlx::query(
            "INSERT INTO sync_schedules \
             (connection_id, interval_seconds, next_run_at, enabled) \
             VALUES ($1, $2, $3, $4) \
             ON CONFLICT (connection_id) DO UPDATE SET \
               interval_seconds = excluded.interval_seconds, \
               next_run_at = excluded.next_run_at, \
               enabled = excluded.enabled",
        )
        .bind(Self::id(schedule.connection_id.as_u128()))
        .bind(i64::from(schedule.interval_seconds))
        .bind(Self::ts(schedule.next_run_at))
        .bind(i64::from(schedule.enabled))
        .execute(&self.writer)
        .await?;
        Ok(SyncSchedule {
            next_run_at: truncate(schedule.next_run_at),
            ..schedule
        })
    }

    async fn get_sync_schedule(
        &self,
        connection_id: ConnectionId,
    ) -> Result<Option<SyncSchedule>, StoreError> {
        sqlx::query(select!(
            sync_schedule_columns,
            "FROM sync_schedules WHERE connection_id = $1"
        ))
        .bind(Self::id(connection_id.as_u128()))
        .fetch_optional(&self.reader)
        .await?
        .as_ref()
        .map(Self::decode_sync_schedule)
        .transpose()
    }

    async fn set_sync_schedule_enabled(
        &self,
        connection_id: ConnectionId,
        enabled: bool,
    ) -> Result<bool, StoreError> {
        let result = sqlx::query("UPDATE sync_schedules SET enabled = $1 WHERE connection_id = $2")
            .bind(i64::from(enabled))
            .bind(Self::id(connection_id.as_u128()))
            .execute(&self.writer)
            .await?;
        Ok(DB::rows_affected(&result) > 0)
    }

    async fn due_sync_schedule(&self, now: Timestamp) -> Result<Option<SyncSchedule>, StoreError> {
        sqlx::query(select!(
            sync_schedule_columns,
            "FROM sync_schedules WHERE enabled = 1 AND next_run_at <= $1 \
             ORDER BY next_run_at LIMIT 1"
        ))
        .bind(Self::ts(now))
        .fetch_optional(&self.reader)
        .await?
        .as_ref()
        .map(Self::decode_sync_schedule)
        .transpose()
    }

    async fn advance_sync_schedule(
        &self,
        connection_id: ConnectionId,
        next_run_at: Timestamp,
    ) -> Result<bool, StoreError> {
        let result =
            sqlx::query("UPDATE sync_schedules SET next_run_at = $1 WHERE connection_id = $2")
                .bind(Self::ts(next_run_at))
                .bind(Self::id(connection_id.as_u128()))
                .execute(&self.writer)
                .await?;
        Ok(DB::rows_affected(&result) > 0)
    }

    // --- Ingestion ----------------------------------------------------

    async fn ingest_transactions(
        &self,
        connection_id: ConnectionId,
        account_id: AccountId,
        incoming: Vec<IncomingTransaction>,
        covered_from: Date,
        covered_through: Date,
        now: Timestamp,
    ) -> Result<(), StoreError> {
        // Validate the whole batch before writing anything.
        let covered_from = date_to_db(covered_from)?;
        let complete_through = date_to_db(covered_through)?;
        let booking_dates: Vec<NaiveDate> = incoming
            .iter()
            .map(|tx| date_to_db(tx.booking_date))
            .collect::<Result<_, _>>()?;
        let value_dates: Vec<Option<NaiveDate>> = incoming
            .iter()
            .map(|tx| tx.value_date.map(date_to_db).transpose())
            .collect::<Result<_, _>>()?;
        let mut incoming_keys: BTreeSet<(String, i64)> = BTreeSet::new();
        for tx in &incoming {
            match (&tx.remote_id, tx.occurrence_index) {
                (Some(id), Some(_)) if id.trim().is_empty() => {
                    return Err(StoreError::InvalidIngestion("blank remote id"));
                }
                (Some(_), None) => {
                    return Err(StoreError::InvalidIngestion(
                        "a remote id without an occurrence index",
                    ));
                }
                (None, Some(_)) => {
                    return Err(StoreError::InvalidIngestion(
                        "an occurrence index without a remote id",
                    ));
                }
                (None, None) if tx.status == TransactionStatus::Booked => {
                    return Err(StoreError::InvalidIngestion(
                        "a booked transaction without a remote id",
                    ));
                }
                (Some(id), Some(index)) => {
                    let key = (id.clone(), i64::from(index));
                    if !incoming_keys.insert(key) {
                        return Err(StoreError::InvalidIngestion(
                            "duplicate remote id in one fetch",
                        ));
                    }
                }
                (None, None) => {}
            }
        }

        struct Stored {
            id: u128,
            remote_id: Option<String>,
            occurrence_index: Option<i64>,
            status: TransactionStatus,
            booking_date: NaiveDate,
            amount_minor: i64,
            currency: String,
            source_connection_id: Option<u128>,
            category_source: CategorySource,
        }
        fn key_of(remote_id: &Option<String>, index: Option<i64>) -> Option<(String, i64)> {
            match (remote_id, index) {
                (Some(id), Some(index)) => Some((id.clone(), index)),
                _ => None,
            }
        }

        let mut tx = self.begin_exclusive().await?;
        let stored: Vec<Stored> = sqlx::query(
            "SELECT id, remote_id, occurrence_index, status, booking_date, amount_minor, \
             currency, source_connection_id, category_source FROM transactions \
             WHERE account_id = $1 ORDER BY id",
        )
        .bind(Self::id(account_id.as_u128()))
        .fetch_all(&mut *tx)
        .await?
        .iter()
        .map(|row| {
            Ok(Stored {
                id: Self::get_id(row, "id")?,
                remote_id: row.try_get("remote_id")?,
                occurrence_index: row.try_get("occurrence_index")?,
                status: status_from_text(&row.try_get::<String, _>("status")?)?,
                booking_date: row.try_get("booking_date")?,
                amount_minor: row.try_get("amount_minor")?,
                currency: row.try_get("currency")?,
                source_connection_id: Self::get_opt_id(row, "source_connection_id")?,
                category_source: category_source_from_text(
                    &row.try_get::<String, _>("category_source")?,
                )?,
            })
        })
        .collect::<Result<_, StoreError>>()?;

        // Rules that may categorize this account's transactions:
        // - personal rules of the sole member seeing the account;
        // - rules of this account, while it is actually shared.
        // A personal rule never leaks onto a shared account, and an account
        // rule never applies once the account is private again.
        let household_id = Self::account_household(&mut tx, account_id).await?;
        let access_rows = sqlx::query(
            "SELECT user_id FROM account_access WHERE account_id = $1 ORDER BY user_id",
        )
        .bind(Self::id(account_id.as_u128()))
        .fetch_all(&mut *tx)
        .await?;
        let sole_owner = match access_rows.as_slice() {
            [row] => Some(UserId::from_u128(Self::get_id(row, "user_id")?)),
            _ => None,
        };
        let shared = access_rows.len() > 1;
        let rules: Vec<CategorizationRule> = sqlx::query(select!(
            rule_columns,
            "FROM categorization_rules WHERE household_id = $1"
        ))
        .bind(Self::id(household_id.as_u128()))
        .fetch_all(&mut *tx)
        .await?
        .iter()
        .map(Self::decode_rule)
        .collect::<Result<_, _>>()?;
        let applicable: Vec<CategorizationRule> = rules
            .into_iter()
            .filter(|rule| match rule.scope {
                RuleScope::Personal(owner) => sole_owner == Some(owner),
                RuleScope::Account(account) => shared && account == account_id,
            })
            .collect();
        // The category a rule would set right now, and its source.
        let assignment = |label: &str| match select_rule(&applicable, label) {
            Some(rule) => (
                Some(Self::id(rule.category.as_u128())),
                category_source_to_text(CategorySource::Rule).to_owned(),
            ),
            None => (
                None,
                category_source_to_text(CategorySource::None).to_owned(),
            ),
        };

        // 1. Rows that already carry their key: a booked row never changes,
        //    a pending one may still be amended by the bank.
        let mut to_insert: Vec<usize> = Vec::new();
        for (index, incoming_tx) in incoming.iter().enumerate() {
            let Some(key) = key_of(
                &incoming_tx.remote_id,
                incoming_tx.occurrence_index.map(i64::from),
            ) else {
                to_insert.push(index);
                continue;
            };
            match stored
                .iter()
                .find(|row| key_of(&row.remote_id, row.occurrence_index).as_ref() == Some(&key))
            {
                Some(row) if row.status == TransactionStatus::Booked => {}
                Some(row) => {
                    // A manual category stays. A row the rules categorized
                    // (or left uncategorized) follows the amended label.
                    if row.category_source == CategorySource::Manual {
                        sqlx::query(
                            "UPDATE transactions SET booking_date = $1, value_date = $2, \
                             amount_minor = $3, currency = $4, label = $5, status = $6 \
                             WHERE id = $7",
                        )
                        .bind(booking_dates[index])
                        .bind(value_dates[index])
                        .bind(incoming_tx.amount.amount_minor())
                        .bind(incoming_tx.amount.currency().as_str().to_owned())
                        .bind(incoming_tx.label.clone())
                        .bind(status_to_text(incoming_tx.status).to_owned())
                        .bind(Self::id(row.id))
                        .execute(&mut *tx)
                        .await?;
                    } else {
                        let (category_id, category_source) = assignment(&incoming_tx.label);
                        sqlx::query(
                            "UPDATE transactions SET booking_date = $1, value_date = $2, \
                             amount_minor = $3, currency = $4, label = $5, status = $6, \
                             category_id = $7, category_source = $8 WHERE id = $9",
                        )
                        .bind(booking_dates[index])
                        .bind(value_dates[index])
                        .bind(incoming_tx.amount.amount_minor())
                        .bind(incoming_tx.amount.currency().as_str().to_owned())
                        .bind(incoming_tx.label.clone())
                        .bind(status_to_text(incoming_tx.status).to_owned())
                        .bind(category_id)
                        .bind(category_source)
                        .bind(Self::id(row.id))
                        .execute(&mut *tx)
                        .await?;
                    }
                }
                None => to_insert.push(index),
            }
        }

        // 2. Pair a booked row that arrived under a new (or no) id with the
        //    pending row it replaces, one-to-one, by date, amount and
        //    currency. Pending candidates sort by id (UUIDv7: creation
        //    order); booked ones by their new key.
        let mut booked_new: Vec<usize> = to_insert
            .iter()
            .copied()
            .filter(|index| incoming[*index].status == TransactionStatus::Booked)
            .collect();
        booked_new.sort_by(|a, b| {
            let key = |index: usize| {
                (
                    incoming[index].remote_id.clone().unwrap_or_default(),
                    incoming[index].occurrence_index.unwrap_or(0),
                )
            };
            key(*a).cmp(&key(*b))
        });
        let mut candidates: Vec<&Stored> = stored
            .iter()
            .filter(|row| row.status == TransactionStatus::Pending)
            .filter(|row| {
                key_of(&row.remote_id, row.occurrence_index)
                    .is_none_or(|key| !incoming_keys.contains(&key))
            })
            .collect();
        candidates.sort_by_key(|row| row.id);
        let mut paired_rows: BTreeSet<u128> = BTreeSet::new();
        let mut paired_keys: BTreeSet<(String, i64)> = BTreeSet::new();
        let mut used: BTreeSet<usize> = BTreeSet::new();
        for candidate in &candidates {
            let found = booked_new.iter().enumerate().find(|(position, index)| {
                !used.contains(position)
                    && booking_dates[**index] == candidate.booking_date
                    && incoming[**index].amount.amount_minor() == candidate.amount_minor
                    && incoming[**index].amount.currency().as_str() == candidate.currency
            });
            let Some((position, index)) = found else {
                continue;
            };
            used.insert(position);
            paired_rows.insert(candidate.id);
            let incoming_tx = &incoming[*index];
            let remote_id = incoming_tx.remote_id.clone().unwrap_or_default();
            let occurrence = i64::from(incoming_tx.occurrence_index.unwrap_or(0));
            paired_keys.insert((remote_id.clone(), occurrence));
            if candidate.category_source == CategorySource::Manual {
                sqlx::query(
                    "UPDATE transactions SET remote_id = $1, occurrence_index = $2, status = $3, \
                     booking_date = $4, value_date = $5, amount_minor = $6, currency = $7, \
                     label = $8, source_connection_id = $9 WHERE id = $10",
                )
                .bind(remote_id)
                .bind(occurrence)
                .bind(status_to_text(TransactionStatus::Booked).to_owned())
                .bind(booking_dates[*index])
                .bind(value_dates[*index])
                .bind(incoming_tx.amount.amount_minor())
                .bind(incoming_tx.amount.currency().as_str().to_owned())
                .bind(incoming_tx.label.clone())
                .bind(Self::id(connection_id.as_u128()))
                .bind(Self::id(candidate.id))
                .execute(&mut *tx)
                .await?;
            } else {
                let (category_id, category_source) = assignment(&incoming_tx.label);
                sqlx::query(
                    "UPDATE transactions SET remote_id = $1, occurrence_index = $2, status = $3, \
                     booking_date = $4, value_date = $5, amount_minor = $6, currency = $7, \
                     label = $8, source_connection_id = $9, category_id = $10, \
                     category_source = $11 WHERE id = $12",
                )
                .bind(remote_id)
                .bind(occurrence)
                .bind(status_to_text(TransactionStatus::Booked).to_owned())
                .bind(booking_dates[*index])
                .bind(value_dates[*index])
                .bind(incoming_tx.amount.amount_minor())
                .bind(incoming_tx.amount.currency().as_str().to_owned())
                .bind(incoming_tx.label.clone())
                .bind(Self::id(connection_id.as_u128()))
                .bind(category_id)
                .bind(category_source)
                .bind(Self::id(candidate.id))
                .execute(&mut *tx)
                .await?;
            }
        }

        // 3. Pending rows without an id are one replaceable set — but only
        //    the set this connection imported. A manual pending transaction
        //    (no source connection) is never touched.
        sqlx::query(
            "DELETE FROM transactions WHERE account_id = $1 AND remote_id IS NULL \
             AND status = $2 AND source_connection_id = $3",
        )
        .bind(Self::id(account_id.as_u128()))
        .bind(status_to_text(TransactionStatus::Pending).to_owned())
        .bind(Self::id(connection_id.as_u128()))
        .execute(&mut *tx)
        .await?;

        // 4. An identified pending row this complete fetch no longer returns
        //    was cancelled or amended: drop it. A day outside the fetched
        //    window is never touched, so a short window cannot delete
        //    anything it did not ask about, and another source's rows (or a
        //    manual one) are left alone.
        for row in &stored {
            if row.status != TransactionStatus::Pending
                || row.remote_id.is_none()
                || row.source_connection_id != Some(connection_id.as_u128())
                || paired_rows.contains(&row.id)
                || row.booking_date > complete_through
                || row.booking_date < covered_from
            {
                continue;
            }
            let absent = key_of(&row.remote_id, row.occurrence_index)
                .is_none_or(|key| !incoming_keys.contains(&key));
            if absent {
                sqlx::query("DELETE FROM transactions WHERE id = $1")
                    .bind(Self::id(row.id))
                    .execute(&mut *tx)
                    .await?;
            }
        }

        // 5. Insert what is left: new keys, and the id-less pending set.
        for &index in &to_insert {
            let incoming_tx = &incoming[index];
            if let Some(key) = key_of(
                &incoming_tx.remote_id,
                incoming_tx.occurrence_index.map(i64::from),
            ) && paired_keys.contains(&key)
            {
                continue;
            }
            let (category_id, category_source) = assignment(&incoming_tx.label);
            sqlx::query(
                "INSERT INTO transactions \
                 (id, account_id, booking_date, value_date, amount_minor, currency, label, \
                  status, remote_id, occurrence_index, source_connection_id, category_id, \
                  category_source, created_at) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)",
            )
            .bind(Self::id(new_id()))
            .bind(Self::id(account_id.as_u128()))
            .bind(booking_dates[index])
            .bind(value_dates[index])
            .bind(incoming_tx.amount.amount_minor())
            .bind(incoming_tx.amount.currency().as_str().to_owned())
            .bind(incoming_tx.label.clone())
            .bind(status_to_text(incoming_tx.status).to_owned())
            .bind(incoming_tx.remote_id.clone())
            .bind(incoming_tx.occurrence_index.map(i64::from))
            .bind(Self::id(connection_id.as_u128()))
            .bind(category_id)
            .bind(category_source)
            .bind(Self::ts(now))
            .execute(&mut *tx)
            .await?;
        }

        // 6. New booked rows may complete internal transfers.
        Self::link_transfers(&mut tx, household_id).await?;

        tx.commit().await?;
        Ok(())
    }

    async fn replace_positions(
        &self,
        account_id: AccountId,
        incoming: Vec<IncomingPosition>,
        observed_at: Timestamp,
    ) -> Result<(), StoreError> {
        let mut tx = self.begin_exclusive().await?;
        // One snapshot per account: whatever the fresh fetch no longer
        // returns disappears with the old rows.
        sqlx::query("DELETE FROM positions WHERE account_id = $1")
            .bind(Self::id(account_id.as_u128()))
            .execute(&mut *tx)
            .await?;
        // A holding that no longer exists has no price. A held instrument
        // keeps its last quote until the quote fetch replaces it, so a
        // positions-only connector (or a failed quote fetch) never wipes the
        // prices it still holds.
        let held: Vec<String> = incoming
            .iter()
            .filter_map(|position| position.isin.clone())
            .collect();
        let delete_quotes = if held.is_empty() {
            "DELETE FROM quotes WHERE account_id = $1".to_owned()
        } else {
            let placeholders: Vec<String> = (0..held.len())
                .map(|index| format!("${}", index + 2))
                .collect();
            format!(
                "DELETE FROM quotes WHERE account_id = $1 AND isin NOT IN ({})",
                placeholders.join(", ")
            )
        };
        // Only placeholders are interpolated, never bank data.
        let mut delete =
            sqlx::query(sqlx::AssertSqlSafe(delete_quotes)).bind(Self::id(account_id.as_u128()));
        for isin in &held {
            delete = delete.bind(isin.clone());
        }
        delete.execute(&mut *tx).await?;
        for (ordinal, position) in incoming.into_iter().enumerate() {
            let ordinal = i64::try_from(ordinal)
                .map_err(|_| StoreError::InvalidIngestion("too many positions"))?;
            sqlx::query(
                "INSERT INTO positions \
                 (account_id, ordinal, isin, name, quantity, unit_price, \
                  unit_cost, market_value_minor, currency, observed_at) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
            )
            .bind(Self::id(account_id.as_u128()))
            .bind(ordinal)
            .bind(position.isin)
            .bind(position.name)
            .bind(position.quantity)
            .bind(position.unit_price)
            .bind(position.unit_cost)
            .bind(position.market_value_minor)
            .bind(position.currency.as_str().to_owned())
            .bind(Self::ts(observed_at))
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    async fn list_positions(&self, account_id: AccountId) -> Result<Vec<Position>, StoreError> {
        sqlx::query(
            "SELECT isin, name, quantity, unit_price, unit_cost, \
             market_value_minor, currency, observed_at FROM positions \
             WHERE account_id = $1 ORDER BY ordinal",
        )
        .bind(Self::id(account_id.as_u128()))
        .fetch_all(&self.reader)
        .await?
        .iter()
        .map(|row| {
            let currency = Currency::new(&row.try_get::<String, _>("currency")?)
                .map_err(|_| StoreError::Corrupt("currency"))?;
            Ok(Position {
                isin: row.try_get("isin")?,
                name: row.try_get("name")?,
                quantity: row.try_get("quantity")?,
                unit_price: row.try_get("unit_price")?,
                unit_cost: row.try_get("unit_cost")?,
                market_value_minor: row.try_get("market_value_minor")?,
                currency,
                observed_at: Self::get_ts(row, "observed_at")?,
            })
        })
        .collect()
    }

    async fn upsert_quotes(
        &self,
        account_id: AccountId,
        incoming: Vec<IncomingQuote>,
        fallback_at: Timestamp,
    ) -> Result<(), StoreError> {
        let mut tx = self.begin_exclusive().await?;
        for quote in incoming {
            let quoted_at = quote.quoted_at.unwrap_or(fallback_at);
            sqlx::query(
                "INSERT INTO quotes (account_id, isin, price, currency, quoted_at) \
                 VALUES ($1, $2, $3, $4, $5) \
                 ON CONFLICT (account_id, isin) DO UPDATE SET \
                     price = excluded.price, \
                     currency = excluded.currency, \
                     quoted_at = excluded.quoted_at",
            )
            .bind(Self::id(account_id.as_u128()))
            .bind(quote.isin)
            .bind(quote.price)
            .bind(quote.currency.as_str().to_owned())
            .bind(Self::ts(quoted_at))
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    async fn list_quotes(&self, account_id: AccountId) -> Result<Vec<Quote>, StoreError> {
        sqlx::query(
            "SELECT isin, price, currency, quoted_at FROM quotes \
             WHERE account_id = $1 ORDER BY isin",
        )
        .bind(Self::id(account_id.as_u128()))
        .fetch_all(&self.reader)
        .await?
        .iter()
        .map(|row| {
            let currency = Currency::new(&row.try_get::<String, _>("currency")?)
                .map_err(|_| StoreError::Corrupt("currency"))?;
            Ok(Quote {
                isin: row.try_get("isin")?,
                price: row.try_get("price")?,
                currency,
                quoted_at: Self::get_ts(row, "quoted_at")?,
            })
        })
        .collect()
    }
}
