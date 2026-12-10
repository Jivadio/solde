// SPDX-License-Identifier: AGPL-3.0-or-later
//! Contract tests: every `Store` method, run against each backend.
//!
//! - SQLite in memory and SQLite as a WAL file always run.
//! - PostgreSQL runs when `SOLDE_TEST_DATABASE_URL` points at a database the
//!   tests may create schemas in (CI starts a `postgres:16` service). Each
//!   test gets its own schema, dropped at the end. Without the variable the
//!   PostgreSQL tests pass after printing why they skipped, except under CI
//!   (`CI` set), where they fail.
//!
//! The store has no compile-time query checking, so these tests are what
//! proves each statement runs on both databases: a new `Store` method needs
//! a test here. All names, emails and IBANs below are fake.

use std::path::PathBuf;
use std::str::FromStr;
use std::sync::Arc;

use chrono::{TimeZone, Utc};
use solde_core_domain::{
    AccountAccess, AccountClaimId, AccountId, AccountKind, BankApplicationId, CategoryColor,
    CategoryId, CategoryKind, CategoryScope, CategorySource, ClaimStatus, ConnectionId, Currency,
    CustomColor, Date, HouseholdId, Money, Permission, Role, RuleMatch, RuleScope, SourceState,
    SyncJobStatus, SyncSourceKind, SyncTriggerKind, TransactionId, TransactionStatus, UserId,
    permission_on,
};
use solde_storage::{
    AccountChanges, Backend, BudgetTransactionsQuery, CategoryChanges, ClaimDisposition,
    ConnectionSourceState, IncomingPosition, IncomingQuote, IncomingTransaction, NewAccount,
    NewAccountClaim, NewAccountSource, NewApiToken, NewBankApplication, NewBudget,
    NewCategorizationRule, NewCategory, NewConnection, NewInvitation, NewMember, NewSession,
    NewSyncJob, NewTransaction, NewUser, ReloginMarker, RuleChanges, SCHEMA_VERSION, SqlStore,
    Store, StoreError, SyncJobLease, SyncJobOutcome, SyncSchedule, Timestamp,
    TransactionCategoryFilter, TransactionCursor, TransactionListFilters, TransferLink,
};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

const PG_URL_VAR: &str = "SOLDE_TEST_DATABASE_URL";
const FAKE_HASH: &str = "$argon2id$v=19$m=19456,t=2,p=1$ZmFrZXNhbHQ$ZmFrZWhhc2hmb3J0ZXN0cw";

// --- Backends ---------------------------------------------------------

fn temp_dir() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("solde-store-test-{}", uuid::Uuid::now_v7()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

async fn with_sqlite_memory<F, Fut>(test: F)
where
    F: FnOnce(Arc<dyn Store>) -> Fut,
    Fut: Future<Output = ()>,
{
    let store = SqlStore::open_sqlite_memory().await.expect("open memory");
    test(Arc::new(store)).await;
}

async fn with_sqlite_file<F, Fut>(test: F)
where
    F: FnOnce(Arc<dyn Store>) -> Fut,
    Fut: Future<Output = ()>,
{
    let dir = temp_dir();
    let store = SqlStore::open_sqlite_file(&dir.join("solde.db"))
        .await
        .expect("open file");
    test(Arc::new(store.clone())).await;
    store.close().await;
    let _ = std::fs::remove_dir_all(dir);
}

/// A fresh PostgreSQL schema, or `None` (with a note) when no database is
/// configured.
async fn pg_schema() -> Option<(PgConnectOptions, String)> {
    let Ok(url) = std::env::var(PG_URL_VAR) else {
        assert!(
            std::env::var_os("CI").is_none(),
            "{PG_URL_VAR} must be set in CI: PostgreSQL tests may not skip there"
        );
        eprintln!("skipping PostgreSQL contract test: {PG_URL_VAR} is not set");
        return None;
    };
    let base = PgConnectOptions::from_str(&url).expect("valid SOLDE_TEST_DATABASE_URL");
    let schema = format!("solde_test_{}", uuid::Uuid::now_v7().simple());
    let admin = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(base.clone())
        .await
        .expect("connect to the test database");
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!("CREATE SCHEMA {schema}")))
        .execute(&admin)
        .await
        .expect("create test schema");
    admin.close().await;
    let options = base.options([("search_path", schema.as_str())]);
    Some((options, schema))
}

async fn drop_pg_schema(options: &PgConnectOptions, schema: &str) {
    if let Ok(pool) = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(options.clone())
        .await
    {
        let _ = sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DROP SCHEMA {schema} CASCADE")))
            .execute(&pool)
            .await;
        pool.close().await;
    }
}

async fn with_postgres<F, Fut>(test: F)
where
    F: FnOnce(Arc<dyn Store>) -> Fut,
    Fut: Future<Output = ()>,
{
    let Some((options, schema)) = pg_schema().await else {
        return;
    };
    let store = SqlStore::connect_postgres(options.clone())
        .await
        .expect("connect postgres");
    test(Arc::new(store.clone())).await;
    store.close().await;
    drop_pg_schema(&options, &schema).await;
}

/// Like [`with_postgres`], on a server whose operator made every
/// transaction REPEATABLE READ by default: the store's locked transactions
/// must still read what committed before the lock.
async fn with_postgres_repeatable_read<F, Fut>(test: F)
where
    F: FnOnce(Arc<dyn Store>) -> Fut,
    Fut: Future<Output = ()>,
{
    let Some((options, schema)) = pg_schema().await else {
        return;
    };
    let options = options.options([("default_transaction_isolation", "repeatable read")]);
    let raw = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(options.clone())
        .await
        .expect("raw connect");
    let (isolation, search_path): (String, String) =
        sqlx::query_as("SELECT current_setting('default_transaction_isolation'), current_schema()")
            .fetch_one(&raw)
            .await
            .expect("settings");
    raw.close().await;
    assert_eq!(isolation, "repeatable read", "the default must apply");
    assert_eq!(search_path, schema, "the test schema must stay selected");
    let store = SqlStore::connect_postgres(options.clone())
        .await
        .expect("connect postgres");
    test(Arc::new(store.clone())).await;
    store.close().await;
    drop_pg_schema(&options, &schema).await;
}

/// The concurrency contracts again, on PostgreSQL with REPEATABLE READ as
/// the server default.
mod postgres_repeatable_read {
    macro_rules! races {
        ($($name:ident),* $(,)?) => {
            $(#[tokio::test] async fn $name() {
                super::with_postgres_repeatable_read(super::$name).await;
            })*
        };
    }
    races!(
        concurrent_bootstrap,
        concurrent_last_owner,
        concurrent_duplicate_iban,
        concurrent_share_and_revoke,
        concurrent_delete_and_revoke,
        concurrent_update_and_demote,
        concurrent_transaction_and_revoke,
        concurrent_sync_job,
        concurrent_accept_and_record,
    );
}

/// Runs each listed contract on every backend.
macro_rules! contracts {
    ($($name:ident),* $(,)?) => {
        mod sqlite_memory {
            $(#[tokio::test] async fn $name() { super::with_sqlite_memory(super::$name).await; })*
        }
        mod sqlite_file {
            $(#[tokio::test] async fn $name() { super::with_sqlite_file(super::$name).await; })*
        }
        mod postgres {
            $(#[tokio::test] async fn $name() { super::with_postgres(super::$name).await; })*
        }
    };
}

contracts!(
    schema_and_backend,
    bootstrap_runs_once,
    users,
    sessions,
    api_tokens,
    invitations,
    revoke_invitation,
    accounts,
    update_account,
    account_access,
    transactions,
    transaction_pages,
    categories,
    categorization_rules,
    ingestion_applies_rules,
    booked_totals,
    transfers,
    budgets,
    q_date,
    connections_and_sources,
    bank_applications,
    account_claims,
    sync_jobs,
    sync_schedules,
    connection_lifecycle,
    unattended_relogin,
    account_identities,
    ingestion,
    positions_and_quotes,
    concurrent_bootstrap,
    last_owner,
    concurrent_last_owner,
    duplicate_iban_follows_visibility,
    concurrent_duplicate_iban,
    concurrent_share_and_revoke,
    concurrent_delete_and_revoke,
    concurrent_transaction_and_revoke,
    concurrent_sync_job,
    concurrent_accept_and_record,
);

// --- Helpers ----------------------------------------------------------

fn member(name: &str, email: &str) -> NewMember {
    NewMember {
        name: name.to_owned(),
        email: email.to_owned(),
        password_hash: FAKE_HASH.to_owned(),
    }
}

fn new_user(household_id: HouseholdId, name: &str, email: &str, role: Role) -> NewUser {
    NewUser {
        household_id,
        name: name.to_owned(),
        email: email.to_owned(),
        role,
        password_hash: FAKE_HASH.to_owned(),
    }
}

fn at(seconds: i64) -> Timestamp {
    Utc.timestamp_opt(1_800_000_000 + seconds, 123_456_789)
        .single()
        .expect("valid instant")
}

fn date(year: i32, month: u8, day: u8) -> Date {
    Date::from_ymd(year, month, day).expect("valid date")
}

fn checking(household_id: HouseholdId, name: &str, iban: Option<&str>) -> NewAccount {
    NewAccount {
        household_id,
        kind: AccountKind::Checking,
        name: name.to_owned(),
        iban: iban.map(str::to_owned),
        currency: Currency::EUR,
        balance_minor: Some(12_345),
    }
}

/// The listing filters a test wants, with no date bounds.
fn category_filter(category: TransactionCategoryFilter) -> TransactionListFilters {
    TransactionListFilters {
        category,
        from: None,
        to: None,
    }
}

fn manual(account_id: AccountId, booking: Date, minor: i64, label: &str) -> NewTransaction {
    NewTransaction {
        account_id,
        booking_date: booking,
        value_date: None,
        amount: Money::from_minor(minor, Currency::EUR),
        label: label.to_owned(),
        status: TransactionStatus::Booked,
        category: None,
    }
}

/// A fake bank connection owned by `owner`, with opaque sealed blobs.
fn connection(home: HouseholdId, owner: UserId) -> NewConnection {
    NewConnection {
        household_id: home,
        owner_user_id: owner,
        connector_id: "fake-bank".to_owned(),
        sealed_credentials: "sealed-fake-credentials".to_owned(),
        sealed_session: None,
    }
}

/// A job trigger with no requester.
fn job(home: HouseholdId, connection_id: ConnectionId) -> NewSyncJob {
    NewSyncJob {
        connection_id,
        household_id: home,
        requested_by: None,
        trigger: SyncTriggerKind::Scheduled,
    }
}

/// One transaction as a connector would report it.
fn incoming(
    remote: Option<(&str, u32)>,
    booking: Date,
    minor: i64,
    status: TransactionStatus,
) -> IncomingTransaction {
    IncomingTransaction {
        remote_id: remote.map(|(id, _)| id.to_owned()),
        occurrence_index: remote.map(|(_, index)| index),
        booking_date: booking,
        value_date: None,
        amount: Money::from_minor(minor, Currency::EUR),
        label: "Fake entry".to_owned(),
        status,
    }
}

/// A household with an admin (Alice) and a member (Bob).
async fn household(store: &dyn Store) -> (HouseholdId, UserId, UserId) {
    let (home, alice) = store
        .bootstrap("Test home", member("Alice Test", "alice@example.test"))
        .await
        .expect("bootstrap");
    let bob = store
        .create_user(new_user(
            home.id,
            "Bob Test",
            "bob@example.test",
            Role::Member,
        ))
        .await
        .expect("create bob");
    (home.id, alice.id, bob.id)
}

fn unknown_user() -> UserId {
    UserId::from_u128(uuid::Uuid::now_v7().as_u128())
}

// --- Contracts --------------------------------------------------------

async fn schema_and_backend(store: Arc<dyn Store>) {
    assert_eq!(
        store.schema_version().await.expect("version"),
        SCHEMA_VERSION
    );
    assert!(matches!(
        store.backend(),
        Backend::Postgres | Backend::Sqlite
    ));
}

async fn bootstrap_runs_once(store: Arc<dyn Store>) {
    assert!(!store.is_bootstrapped().await.expect("fresh"));
    let (home, admin) = store
        .bootstrap("Test home", member("Alice Test", "alice@example.test"))
        .await
        .expect("bootstrap");
    assert_eq!(home.name, "Test home");
    assert_eq!(admin.role, Role::Admin);
    assert_eq!(admin.household_id, home.id);
    assert!(store.is_bootstrapped().await.expect("bootstrapped"));
    assert_eq!(
        store.get_household(home.id).await.expect("get"),
        Some(home.clone())
    );
    assert_eq!(
        store
            .get_household(HouseholdId::from_u128(7))
            .await
            .expect("get unknown"),
        None
    );
    let again = store
        .bootstrap("Other home", member("Eve Test", "eve@example.test"))
        .await;
    assert!(matches!(again, Err(StoreError::Conflict)), "{again:?}");
    // The refused bootstrap left nothing behind.
    assert_eq!(store.list_users(home.id).await.expect("list").len(), 1);
}

async fn users(store: Arc<dyn Store>) {
    let (home, alice, bob) = household(&*store).await;
    let users = store.list_users(home).await.expect("list");
    assert_eq!(
        users.iter().map(|u| u.id).collect::<Vec<_>>(),
        vec![alice, bob],
        "oldest first"
    );
    let fetched = store.get_user(bob).await.expect("get").expect("bob exists");
    assert_eq!(fetched.name, "Bob Test");
    assert_eq!(fetched.role, Role::Member);
    assert_eq!(store.get_user(unknown_user()).await.expect("get"), None);

    let taken = store
        .create_user(new_user(
            home,
            "Bob Again",
            "bob@example.test",
            Role::Member,
        ))
        .await;
    assert!(matches!(taken, Err(StoreError::Conflict)), "{taken:?}");
    let orphan = store
        .create_user(new_user(
            HouseholdId::from_u128(42),
            "Nobody",
            "nobody@example.test",
            Role::Member,
        ))
        .await;
    assert!(
        matches!(orphan, Err(StoreError::MissingReference)),
        "{orphan:?}"
    );

    let credentials = store
        .find_credentials("bob@example.test")
        .await
        .expect("find")
        .expect("bob has credentials");
    assert_eq!(credentials.user.id, bob);
    assert_eq!(credentials.password_hash, FAKE_HASH);
    assert!(
        store
            .find_credentials("BOB@example.test")
            .await
            .expect("find")
            .is_none(),
        "emails are compared as given (callers normalize)"
    );

    store
        .set_password_hash(bob, "$argon2id$fake-new-hash")
        .await
        .expect("set hash");
    let updated = store
        .find_credentials("bob@example.test")
        .await
        .expect("find")
        .expect("still there");
    assert_eq!(updated.password_hash, "$argon2id$fake-new-hash");
    assert!(matches!(
        store.set_password_hash(unknown_user(), "x").await,
        Err(StoreError::NotFound)
    ));
}

async fn sessions(store: Arc<dyn Store>) {
    let (_, alice, bob) = household(&*store).await;
    let session = store
        .create_session(NewSession {
            user_id: alice,
            token_hash: "session-hash-a".to_owned(),
            expires_at: at(3600),
        })
        .await
        .expect("create");
    assert_eq!(session.user_id, alice);
    assert_eq!(session.expires_at.timestamp_subsec_nanos(), 123_456_000);

    let found = store
        .find_session("session-hash-a", at(0))
        .await
        .expect("find")
        .expect("valid session");
    assert_eq!(found, session, "round-trips exactly (microseconds)");
    assert!(
        store
            .find_session("session-hash-a", at(3600))
            .await
            .expect("find")
            .is_none(),
        "expired at its expiry instant"
    );
    assert!(
        store
            .find_session("other-hash", at(0))
            .await
            .expect("find")
            .is_none()
    );
    let duplicate = store
        .create_session(NewSession {
            user_id: bob,
            token_hash: "session-hash-a".to_owned(),
            expires_at: at(60),
        })
        .await;
    assert!(
        matches!(duplicate, Err(StoreError::Conflict)),
        "{duplicate:?}"
    );

    store
        .create_session(NewSession {
            user_id: bob,
            token_hash: "session-hash-b".to_owned(),
            expires_at: at(60),
        })
        .await
        .expect("create b");
    assert_eq!(
        store.delete_expired_sessions(at(60)).await.expect("purge"),
        1
    );
    assert!(
        store
            .find_session("session-hash-b", at(0))
            .await
            .expect("find")
            .is_none(),
        "purged"
    );
    assert!(
        store
            .delete_session("session-hash-a")
            .await
            .expect("logout")
    );
    assert!(
        !store
            .delete_session("session-hash-a")
            .await
            .expect("logout twice")
    );
}

async fn api_tokens(store: Arc<dyn Store>) {
    let (_, alice, bob) = household(&*store).await;
    let forever = store
        .create_api_token(NewApiToken {
            user_id: alice,
            name: "Laptop".to_owned(),
            token_hash: "token-hash-1".to_owned(),
            expires_at: None,
        })
        .await
        .expect("create");
    let short = store
        .create_api_token(NewApiToken {
            user_id: alice,
            name: "Script".to_owned(),
            token_hash: "token-hash-2".to_owned(),
            expires_at: Some(at(10)),
        })
        .await
        .expect("create");

    assert_eq!(
        store
            .find_api_token("token-hash-1", at(1_000_000))
            .await
            .expect("find"),
        Some(forever.clone())
    );
    assert_eq!(
        store
            .find_api_token("token-hash-2", at(0))
            .await
            .expect("find"),
        Some(short.clone())
    );
    assert!(
        store
            .find_api_token("token-hash-2", at(10))
            .await
            .expect("find")
            .is_none(),
        "expired"
    );
    assert_eq!(
        store.list_api_tokens(alice).await.expect("list"),
        vec![forever.clone(), short.clone()]
    );
    assert!(store.list_api_tokens(bob).await.expect("list").is_empty());

    store
        .touch_api_token(forever.id, at(5))
        .await
        .expect("touch");
    let touched = store
        .find_api_token("token-hash-1", at(6))
        .await
        .expect("find")
        .expect("still valid");
    assert_eq!(touched.last_used_at, Some(at(5).trunc_micros()));
    assert!(matches!(
        store.touch_api_token(uuid::Uuid::now_v7(), at(5)).await,
        Err(StoreError::NotFound)
    ));

    assert!(
        !store
            .delete_api_token(bob, forever.id)
            .await
            .expect("bob cannot revoke alice's token")
    );
    assert!(
        store
            .delete_api_token(alice, forever.id)
            .await
            .expect("revoke")
    );
    assert_eq!(
        store.list_api_tokens(alice).await.expect("list"),
        vec![short]
    );
}

async fn invitations(store: Arc<dyn Store>) {
    let (home, alice, _) = household(&*store).await;
    let invite = store
        .create_invitation(NewInvitation {
            household_id: home,
            role: Role::Member,
            token_hash: "invite-hash-1".to_owned(),
            created_by: alice,
            expires_at: at(3600),
        })
        .await
        .expect("create");
    let expired = store
        .create_invitation(NewInvitation {
            household_id: home,
            role: Role::Admin,
            token_hash: "invite-hash-2".to_owned(),
            created_by: alice,
            expires_at: at(10),
        })
        .await
        .expect("create");
    assert_eq!(
        store
            .find_invitation("invite-hash-1", at(0))
            .await
            .expect("find"),
        Some(invite.clone())
    );
    assert_eq!(
        store.list_invitations(home).await.expect("list"),
        vec![expired.clone(), invite.clone()],
        "newest first"
    );

    // A taken email: refused, and the invitation stays usable.
    let taken = store
        .accept_invitation("invite-hash-1", member("Copy", "alice@example.test"), at(1))
        .await;
    assert!(matches!(taken, Err(StoreError::Conflict)), "{taken:?}");
    assert!(
        store
            .find_invitation("invite-hash-1", at(1))
            .await
            .expect("find")
            .is_some()
    );

    let carol = store
        .accept_invitation(
            "invite-hash-1",
            member("Carol Test", "carol@example.test"),
            at(2),
        )
        .await
        .expect("accept");
    assert_eq!(carol.household_id, home);
    assert_eq!(carol.role, Role::Member);
    assert!(
        store
            .find_invitation("invite-hash-1", at(3))
            .await
            .expect("find")
            .is_none(),
        "used"
    );
    let used = store
        .accept_invitation("invite-hash-1", member("Dan", "dan@example.test"), at(3))
        .await;
    assert!(matches!(used, Err(StoreError::NotFound)), "{used:?}");
    let late = store
        .accept_invitation("invite-hash-2", member("Dan", "dan@example.test"), at(10))
        .await;
    assert!(matches!(late, Err(StoreError::NotFound)), "{late:?}");
    let unknown = store
        .accept_invitation("nope", member("Dan", "dan@example.test"), at(0))
        .await;
    assert!(matches!(unknown, Err(StoreError::NotFound)), "{unknown:?}");

    let listed = store.list_invitations(home).await.expect("list");
    let accepted = listed
        .iter()
        .find(|i| i.id == invite.id)
        .expect("still listed");
    assert_eq!(accepted.accepted_by, Some(carol.id));
    assert_eq!(accepted.accepted_at, Some(at(2).trunc_micros()));
}

async fn revoke_invitation(store: Arc<dyn Store>) {
    let (home, alice, _) = household(&*store).await;
    let invite = |hash: &str, expires_at| NewInvitation {
        household_id: home,
        role: Role::Member,
        token_hash: hash.to_owned(),
        created_by: alice,
        expires_at,
    };
    let pending = store
        .create_invitation(invite("revoke-hash-1", at(3600)))
        .await
        .expect("create");
    let expired = store
        .create_invitation(invite("revoke-hash-2", at(10)))
        .await
        .expect("create");
    let accepted = store
        .create_invitation(invite("revoke-hash-3", at(3600)))
        .await
        .expect("create");
    store
        .accept_invitation(
            "revoke-hash-3",
            member("Carol Test", "carol@example.test"),
            at(1),
        )
        .await
        .expect("accept");

    // Another household's id never matches.
    let elsewhere = HouseholdId::from_u128(uuid::Uuid::now_v7().as_u128());
    assert!(
        !store
            .revoke_invitation(elsewhere, pending.id)
            .await
            .expect("revoke")
    );
    assert!(
        store
            .revoke_invitation(home, pending.id)
            .await
            .expect("revoke")
    );
    assert!(
        !store
            .revoke_invitation(home, pending.id)
            .await
            .expect("revoke twice")
    );
    // The token is gone: it can neither be found nor accepted.
    assert!(
        store
            .find_invitation("revoke-hash-1", at(2))
            .await
            .expect("find")
            .is_none()
    );
    let reused = store
        .accept_invitation("revoke-hash-1", member("Dan", "dan@example.test"), at(2))
        .await;
    assert!(matches!(reused, Err(StoreError::NotFound)), "{reused:?}");
    // Expired invitations are still pending, so they can be revoked;
    // accepted ones stay.
    assert!(
        store
            .revoke_invitation(home, expired.id)
            .await
            .expect("revoke expired")
    );
    assert!(
        !store
            .revoke_invitation(home, accepted.id)
            .await
            .expect("revoke accepted")
    );
    let listed = store.list_invitations(home).await.expect("list");
    assert_eq!(
        listed.iter().map(|i| i.id).collect::<Vec<_>>(),
        vec![accepted.id]
    );
}

async fn update_account(store: Arc<dyn Store>) {
    let (home, alice, bob) = household(&*store).await;
    let account = store
        .create_account(
            checking(
                home,
                "Alice checking",
                Some("FR76 0000 0000 0000 0000 0000 001"),
            ),
            alice,
        )
        .await
        .expect("create");
    let other = store
        .create_account(checking(home, "Untouched", None), alice)
        .await
        .expect("create");
    let rename = |name: &str| AccountChanges {
        name: Some(name.to_owned()),
        balance_minor: None,
    };

    // Nothing to change: the account comes back as it is.
    let same = store
        .update_account(alice, account.id, AccountChanges::default())
        .await
        .expect("update");
    assert_eq!(same, account);

    let renamed = store
        .update_account(alice, account.id, rename("Joint checking"))
        .await
        .expect("rename");
    assert_eq!(renamed.name, "Joint checking");
    assert_eq!(renamed.balance, account.balance, "balance kept");
    assert_eq!(renamed.iban, account.iban, "IBAN kept");

    let rebalanced = store
        .update_account(
            alice,
            account.id,
            AccountChanges {
                name: None,
                balance_minor: Some(Some(-4_200)),
            },
        )
        .await
        .expect("set balance");
    assert_eq!(rebalanced.name, "Joint checking", "name kept");
    assert_eq!(
        rebalanced.balance,
        Some(Money::from_minor(-4_200, Currency::EUR))
    );

    let cleared = store
        .update_account(
            alice,
            account.id,
            AccountChanges {
                name: None,
                balance_minor: Some(None),
            },
        )
        .await
        .expect("clear balance");
    assert_eq!(cleared.balance, None);
    assert_eq!(
        store.get_account(account.id).await.expect("get"),
        Some(cleared.clone())
    );
    assert_eq!(
        store.get_account(other.id).await.expect("get"),
        Some(other),
        "other accounts untouched"
    );

    // The actor's own grant decides, in the store too: none is NotFound,
    // a weaker one Forbidden, and the account stays as it was.
    let no_grant = store
        .update_account(bob, account.id, rename("Taken over"))
        .await;
    assert!(
        matches!(no_grant, Err(StoreError::NotFound)),
        "no grant must be not found"
    );
    for permission in [Permission::Read, Permission::Write] {
        store
            .set_account_access(
                alice,
                AccountAccess {
                    account_id: account.id,
                    user_id: bob,
                    permission,
                },
            )
            .await
            .expect("share");
        let weaker = store
            .update_account(bob, account.id, rename("Taken over"))
            .await;
        assert!(
            matches!(weaker, Err(StoreError::Forbidden)),
            "{permission:?} must be forbidden"
        );
    }
    assert_eq!(
        store.get_account(account.id).await.expect("get"),
        Some(cleared),
        "refused edits change nothing"
    );

    let unknown = AccountId::from_u128(uuid::Uuid::now_v7().as_u128());
    let missing = store.update_account(alice, unknown, rename("Ghost")).await;
    assert!(matches!(missing, Err(StoreError::NotFound)));
    let stranger = store
        .update_account(unknown_user(), account.id, rename("Ghost"))
        .await;
    assert!(matches!(stranger, Err(StoreError::NotFound)));
}

/// Alice demotes Bob to a reader while Bob, a co-owner until then, renames
/// the account: one of them wins, and a demoted Bob never edits it.
async fn concurrent_update_and_demote(store: Arc<dyn Store>) {
    let (home, alice, bob) = household(&*store).await;
    for round in 0..RACE_ROUNDS {
        let account = store
            .create_account(checking(home, &format!("Joint {round}"), None), alice)
            .await
            .expect("account");
        store
            .set_account_access(
                alice,
                AccountAccess {
                    account_id: account.id,
                    user_id: bob,
                    permission: Permission::Owner,
                },
            )
            .await
            .expect("second owner");
        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        let demote = {
            let (store, barrier) = (Arc::clone(&store), Arc::clone(&barrier));
            tokio::spawn(async move {
                barrier.wait().await;
                store
                    .set_account_access(
                        alice,
                        AccountAccess {
                            account_id: account.id,
                            user_id: bob,
                            permission: Permission::Read,
                        },
                    )
                    .await
            })
        };
        let update = {
            let (store, barrier) = (Arc::clone(&store), Arc::clone(&barrier));
            tokio::spawn(async move {
                barrier.wait().await;
                store
                    .update_account(
                        bob,
                        account.id,
                        AccountChanges {
                            name: Some("Renamed by Bob".to_owned()),
                            balance_minor: Some(Some(1)),
                        },
                    )
                    .await
            })
        };
        let demoted = demote.await.expect("task");
        let updated = update.await.expect("task");
        assert!(demoted.is_ok(), "round {round}: the demotion always lands");
        let stored = store
            .get_account(account.id)
            .await
            .expect("get")
            .expect("exists");
        match updated {
            // Bob edited first, then lost ownership.
            Ok(_) => assert_eq!(stored.name, "Renamed by Bob", "round {round}"),
            // Alice demoted first: Bob's edit is refused and changes nothing.
            Err(StoreError::Forbidden) => {
                assert_eq!(stored, account, "round {round}");
            }
            Err(_) => panic!("round {round}: unexpected update error"),
        }
    }
}

async fn accounts(store: Arc<dyn Store>) {
    let (home, alice, bob) = household(&*store).await;
    let account = store
        .create_account(
            checking(
                home,
                "Alice checking",
                Some("FR76 0000 0000 0000 0000 0000 001"),
            ),
            alice,
        )
        .await
        .expect("create");
    assert_eq!(
        account.balance,
        Some(Money::from_minor(12_345, Currency::EUR))
    );
    assert_eq!(
        store.get_account(account.id).await.expect("get"),
        Some(account.clone())
    );
    assert_eq!(
        store.list_account_access(account.id).await.expect("access"),
        vec![AccountAccess {
            account_id: account.id,
            user_id: alice,
            permission: Permission::Owner,
        }],
        "creator becomes owner"
    );

    // IBANs are unique only among the accounts the owner can see: a member
    // must not learn that an IBAN is taken by an account they cannot see.
    let copy = store
        .create_account(
            checking(home, "Copy", Some("fr7600000000000000000000001")),
            bob,
        )
        .await
        .expect("same IBAN, another member");
    for (name, owner) in [("Alice twice", alice), ("Bob twice", bob)] {
        let duplicate = store
            .create_account(
                checking(home, name, Some("FR76 0000 0000 0000 0000 0000 001")),
                owner,
            )
            .await;
        assert!(
            matches!(duplicate, Err(StoreError::DuplicateIban)),
            "an IBAN the owner already sees must be a duplicate"
        );
    }
    // No IBAN (or a blank one) is stored as none.
    let cash = store
        .create_account(
            NewAccount {
                kind: AccountKind::Savings,
                currency: Currency::USD,
                balance_minor: None,
                ..checking(home, "Bob savings", None)
            },
            bob,
        )
        .await
        .expect("no iban");
    let blank = store
        .create_account(checking(home, "Bob wallet", Some("   ")), bob)
        .await
        .expect("blank iban");
    assert_eq!(blank.iban, None);
    assert_eq!(cash.balance, None);
    assert_eq!(cash.currency, Currency::USD);

    // An unknown owner rolls the whole creation back.
    let orphan = store
        .create_account(checking(home, "Orphan", None), unknown_user())
        .await;
    // Static messages: the results may carry account data, which must not
    // be printed, even in a failing test.
    assert!(
        matches!(orphan, Err(StoreError::MissingReference)),
        "an unknown owner must be a missing reference"
    );
    let listed = store.list_accounts(home).await.expect("list");
    assert_eq!(
        listed.iter().map(|a| a.id).collect::<Vec<_>>(),
        vec![account.id, copy.id, cash.id, blank.id]
    );

    store
        .create_transaction(
            alice,
            manual(account.id, date(2026, 1, 2), -500, "Fake shop"),
        )
        .await
        .expect("transaction");
    // Only an owner may delete, checked on the actor's own grant inside the
    // transaction: none is `NotFound`, a lower one `Forbidden`.
    let invisible = store.delete_account(bob, account.id).await;
    assert!(
        matches!(invisible, Err(StoreError::NotFound)),
        "an actor without a grant must get not found"
    );
    store
        .set_account_access(
            alice,
            AccountAccess {
                account_id: account.id,
                user_id: bob,
                permission: Permission::Write,
            },
        )
        .await
        .expect("share");
    let writer = store.delete_account(bob, account.id).await;
    assert!(
        matches!(writer, Err(StoreError::Forbidden)),
        "a writer may not delete"
    );
    assert!(
        store
            .delete_account(alice, account.id)
            .await
            .expect("delete")
    );
    // Gone, with Alice's grant: deleting again is `NotFound`.
    let twice = store.delete_account(alice, account.id).await;
    assert!(
        matches!(twice, Err(StoreError::NotFound)),
        "deleting twice must be not found"
    );
    assert_eq!(store.get_account(account.id).await.expect("get"), None);
    assert!(
        store
            .list_account_access(account.id)
            .await
            .expect("access")
            .is_empty(),
        "grants cascade"
    );
    assert!(
        store
            .list_transactions(account.id, 10)
            .await
            .expect("list")
            .is_empty(),
        "transactions cascade"
    );
    // Deleting one account leaves the others untouched.
    store
        .create_account(
            checking(home, "Alice again", Some("FR7600000000000000000000001")),
            alice,
        )
        .await
        .expect("recreate");
}

async fn account_access(store: Arc<dyn Store>) {
    let (home, alice, bob) = household(&*store).await;
    let private = store
        .create_account(checking(home, "Alice private", None), alice)
        .await
        .expect("private");
    let joint = store
        .create_account(checking(home, "Joint", None), alice)
        .await
        .expect("joint");
    store
        .set_account_access(
            alice,
            AccountAccess {
                account_id: joint.id,
                user_id: bob,
                permission: Permission::Read,
            },
        )
        .await
        .expect("share");

    let grants = store.list_household_access(home).await.expect("grants");
    assert_eq!(grants.len(), 3);
    assert_eq!(
        permission_on(&grants, bob, joint.id),
        Some(Permission::Read)
    );
    assert_eq!(
        permission_on(&grants, bob, private.id),
        None,
        "private stays private"
    );

    // One grant per pair: setting again changes it.
    store
        .set_account_access(
            alice,
            AccountAccess {
                account_id: joint.id,
                user_id: bob,
                permission: Permission::Write,
            },
        )
        .await
        .expect("upgrade");
    let joint_grants = store.list_account_access(joint.id).await.expect("grants");
    assert_eq!(joint_grants.len(), 2);
    assert_eq!(
        permission_on(&joint_grants, bob, joint.id),
        Some(Permission::Write)
    );

    let result = store
        .set_account_access(
            alice,
            AccountAccess {
                account_id: joint.id,
                user_id: unknown_user(),
                permission: Permission::Read,
            },
        )
        .await;
    assert!(
        matches!(result, Err(StoreError::MissingReference)),
        "a grant to an unknown user must be a missing reference"
    );

    // The actor's own grant is checked inside the transaction: none (an
    // account they cannot see, or an unknown one) is `NotFound`, before
    // anything else is looked at; one that does not allow sharing is
    // `Forbidden`.
    let before = store.list_household_access(home).await.expect("grants");
    let to_alice = |account_id| AccountAccess {
        account_id,
        user_id: alice,
        permission: Permission::Read,
    };
    for (actor, account_id) in [
        (bob, private.id),
        (alice, AccountId::from_u128(9)),
        (unknown_user(), joint.id),
    ] {
        let set = store.set_account_access(actor, to_alice(account_id)).await;
        let revoke = store.revoke_account_access(actor, account_id, alice).await;
        assert!(
            matches!(set, Err(StoreError::NotFound)) && matches!(revoke, Err(StoreError::NotFound)),
            "an actor without a grant must get not found"
        );
    }
    let set = store.set_account_access(bob, to_alice(joint.id)).await;
    let revoke = store.revoke_account_access(bob, joint.id, alice).await;
    assert!(
        matches!(set, Err(StoreError::Forbidden)) && matches!(revoke, Err(StoreError::Forbidden)),
        "a writer may not share"
    );
    assert_eq!(
        store.list_household_access(home).await.expect("grants"),
        before,
        "refused changes wrote nothing"
    );

    assert!(
        store
            .revoke_account_access(alice, joint.id, bob)
            .await
            .expect("revoke")
    );
    assert!(
        !store
            .revoke_account_access(alice, joint.id, bob)
            .await
            .expect("revoke twice")
    );
    let grants = store.list_household_access(home).await.expect("grants");
    assert_eq!(permission_on(&grants, bob, joint.id), None);
}

async fn transactions(store: Arc<dyn Store>) {
    let (home, alice, bob) = household(&*store).await;
    let account = store
        .create_account(checking(home, "Alice checking", None), alice)
        .await
        .expect("account");
    let older = store
        .create_transaction(
            alice,
            NewTransaction {
                value_date: Some(date(2026, 1, 3)),
                status: TransactionStatus::Pending,
                ..manual(account.id, date(2026, 1, 1), i64::MIN, "Fake bakery, été")
            },
        )
        .await
        .expect("older");
    let newer = store
        .create_transaction(
            alice,
            manual(account.id, date(2026, 2, 1), i64::MAX, "Fake salary"),
        )
        .await
        .expect("newer");
    let same_day = store
        .create_transaction(
            alice,
            manual(account.id, date(2026, 2, 1), 0, "Fake refund"),
        )
        .await
        .expect("same day");

    let fetched = store
        .get_transaction(older.id)
        .await
        .expect("get")
        .expect("exists");
    assert_eq!(fetched, older);
    assert_eq!(fetched.amount.amount_minor(), i64::MIN);
    assert_eq!(fetched.value_date, Some(date(2026, 1, 3)));
    assert_eq!(fetched.category_source, CategorySource::None);
    assert_eq!(fetched.remote_id, None);
    assert_eq!(
        store
            .get_transaction(TransactionId::from_u128(5))
            .await
            .expect("get"),
        None
    );

    let listed = store.list_transactions(account.id, 10).await.expect("list");
    assert_eq!(
        listed.iter().map(|t| t.id).collect::<Vec<_>>(),
        vec![same_day.id, newer.id, older.id],
        "newest booking date first, then newest id"
    );
    assert_eq!(
        store
            .list_transactions(account.id, 1)
            .await
            .expect("limit")
            .len(),
        1
    );

    // The actor's own grant is checked inside the transaction: none (an
    // unknown account, or one they cannot see) is `NotFound`, a read-only
    // grant is `Forbidden`.
    let orphan = store
        .create_transaction(
            alice,
            manual(AccountId::from_u128(3), date(2026, 1, 1), 1, "x"),
        )
        .await;
    assert!(matches!(orphan, Err(StoreError::NotFound)), "{orphan:?}");
    let invisible = store
        .create_transaction(bob, manual(account.id, date(2026, 1, 1), 1, "x"))
        .await;
    assert!(
        matches!(invisible, Err(StoreError::NotFound)),
        "{invisible:?}"
    );
    store
        .set_account_access(
            alice,
            AccountAccess {
                account_id: account.id,
                user_id: bob,
                permission: Permission::Read,
            },
        )
        .await
        .expect("share read-only");
    let read_only = store
        .create_transaction(bob, manual(account.id, date(2026, 1, 1), 1, "x"))
        .await;
    assert!(
        matches!(read_only, Err(StoreError::Forbidden)),
        "{read_only:?}"
    );
    assert_eq!(
        store
            .list_transactions(account.id, 10)
            .await
            .expect("list")
            .len(),
        3,
        "refused transactions wrote nothing"
    );
}

async fn transaction_pages(store: Arc<dyn Store>) {
    let (home, alice, _bob) = household(&*store).await;
    let first = store
        .create_account(checking(home, "First", None), alice)
        .await
        .expect("first account");
    let second = store
        .create_account(checking(home, "Second", None), alice)
        .await
        .expect("second account");
    let category = store
        .create_category(NewCategory {
            household_id: home,
            scope: CategoryScope::Household,
            key: None,
            name: "Fake category".to_owned(),
            kind: CategoryKind::Expense,
            color: CategoryColor::Pine,
            custom_color: None,
        })
        .await
        .expect("category");

    // Three rows share a booking date across two accounts, then one is older.
    let first_row = store
        .create_transaction(alice, manual(first.id, date(2026, 3, 2), -100, "First"))
        .await
        .expect("first row");
    let categorized = store
        .create_transaction(alice, manual(second.id, date(2026, 3, 2), -200, "Second"))
        .await
        .expect("second row");
    let third_row = store
        .create_transaction(alice, manual(first.id, date(2026, 3, 2), -300, "Third"))
        .await
        .expect("third row");
    let older = store
        .create_transaction(alice, manual(second.id, date(2026, 2, 28), -400, "Older"))
        .await
        .expect("older row");
    store
        .set_transaction_category(alice, categorized.id, Some(category.id))
        .await
        .expect("categorize");

    let accounts = [first.id, second.id];
    let first_page = store
        .list_transactions_in_accounts(
            &accounts,
            category_filter(TransactionCategoryFilter::Any),
            None,
            2,
        )
        .await
        .expect("first page");
    assert_eq!(
        first_page.iter().map(|row| row.id).collect::<Vec<_>>(),
        vec![third_row.id, categorized.id],
        "newest date, then newest id, across accounts"
    );

    let cursor = TransactionCursor {
        booking_date: first_page[1].booking_date,
        id: first_page[1].id,
    };
    let second_page = store
        .list_transactions_in_accounts(
            &accounts,
            category_filter(TransactionCategoryFilter::Any),
            Some(cursor),
            2,
        )
        .await
        .expect("second page");
    assert_eq!(
        second_page.iter().map(|row| row.id).collect::<Vec<_>>(),
        vec![first_row.id, older.id],
        "a cursor never repeats or skips a row"
    );

    let last = second_page[1].clone();
    assert!(
        store
            .list_transactions_in_accounts(
                &accounts,
                category_filter(TransactionCategoryFilter::Any),
                Some(TransactionCursor {
                    booking_date: last.booking_date,
                    id: last.id,
                }),
                2,
            )
            .await
            .expect("last page")
            .is_empty(),
        "the walk ends exactly once every row was returned"
    );

    let categorized_rows = store
        .list_transactions_in_accounts(
            &accounts,
            category_filter(TransactionCategoryFilter::Category(category.id)),
            None,
            10,
        )
        .await
        .expect("by category");
    assert_eq!(
        categorized_rows
            .iter()
            .map(|row| row.id)
            .collect::<Vec<_>>(),
        vec![categorized.id]
    );

    let uncategorized = store
        .list_transactions_in_accounts(
            &accounts,
            category_filter(TransactionCategoryFilter::Uncategorized),
            None,
            10,
        )
        .await
        .expect("uncategorized");
    assert_eq!(
        uncategorized.iter().map(|row| row.id).collect::<Vec<_>>(),
        vec![third_row.id, first_row.id, older.id]
    );

    let march = store
        .list_transactions_in_accounts(
            &accounts,
            TransactionListFilters {
                category: TransactionCategoryFilter::Any,
                from: Some(date(2026, 3, 1)),
                to: Some(date(2026, 3, 31)),
            },
            None,
            10,
        )
        .await
        .expect("march");
    assert_eq!(
        march.iter().map(|row| row.id).collect::<Vec<_>>(),
        vec![third_row.id, categorized.id, first_row.id],
        "both bounds are inclusive and keep the listing order"
    );
    let one_day = store
        .list_transactions_in_accounts(
            &accounts,
            TransactionListFilters {
                category: TransactionCategoryFilter::Any,
                from: Some(date(2026, 2, 28)),
                to: Some(date(2026, 2, 28)),
            },
            None,
            10,
        )
        .await
        .expect("one day");
    assert_eq!(
        one_day.iter().map(|row| row.id).collect::<Vec<_>>(),
        vec![older.id],
        "a single-day range includes that day"
    );
    let empty_range = store
        .list_transactions_in_accounts(
            &accounts,
            TransactionListFilters {
                category: TransactionCategoryFilter::Any,
                from: Some(date(2026, 4, 1)),
                to: Some(date(2026, 4, 30)),
            },
            None,
            10,
        )
        .await
        .expect("empty range");
    assert!(empty_range.is_empty(), "outside the range lists nothing");

    assert!(
        store
            .list_transactions_in_accounts(
                &[],
                category_filter(TransactionCategoryFilter::Any),
                None,
                10,
            )
            .await
            .expect("no account")
            .is_empty(),
        "no visible account lists nothing"
    );
    assert!(
        store
            .list_transactions_in_accounts(
                &[second.id],
                category_filter(TransactionCategoryFilter::Any),
                None,
                10,
            )
            .await
            .expect("one account")
            .iter()
            .all(|row| row.account_id == second.id),
        "only the requested accounts are listed"
    );
}

async fn categories(store: Arc<dyn Store>) {
    let (home, alice, bob) = household(&*store).await;
    let groceries = store
        .create_category(NewCategory {
            household_id: home,
            scope: CategoryScope::Household,
            key: Some("groceries".to_owned()),
            name: "Groceries".to_owned(),
            kind: CategoryKind::Expense,
            color: CategoryColor::Pine,
            custom_color: None,
        })
        .await
        .expect("household category");
    assert_eq!(groceries.scope, CategoryScope::Household);
    assert!(!groceries.archived);
    assert_eq!(groceries.key.as_deref(), Some("groceries"));

    // One default category per household and key.
    let duplicate = store
        .create_category(NewCategory {
            household_id: home,
            scope: CategoryScope::Household,
            key: Some("groceries".to_owned()),
            name: "Courses".to_owned(),
            kind: CategoryKind::Expense,
            color: CategoryColor::Pine,
            custom_color: None,
        })
        .await;
    assert!(
        matches!(duplicate, Err(StoreError::Conflict)),
        "{duplicate:?}"
    );

    // Personal categories carry no key, so names may repeat.
    let personal = store
        .create_category(NewCategory {
            household_id: home,
            scope: CategoryScope::Personal(alice),
            key: None,
            name: "Groceries".to_owned(),
            kind: CategoryKind::Expense,
            color: CategoryColor::Ochre,
            custom_color: Some(CustomColor::parse("#123456").expect("hex")),
        })
        .await
        .expect("personal category");
    assert_eq!(personal.scope, CategoryScope::Personal(alice));
    assert_eq!(
        store.get_category(personal.id).await.expect("get"),
        Some(personal.clone())
    );
    assert_eq!(
        store
            .get_category(CategoryId::from_u128(uuid::Uuid::now_v7().as_u128()))
            .await
            .expect("unknown"),
        None
    );

    let listed = store.list_categories(home).await.expect("list");
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[0].id, groceries.id, "household first");

    let renamed = store
        .update_category(
            personal.id,
            CategoryChanges {
                name: Some("Weekly shop".to_owned()),
                kind: Some(CategoryKind::Income),
                color: Some(CategoryColor::Teal),
                custom_color: Some(None),
            },
        )
        .await
        .expect("update");
    assert_eq!(renamed.name, "Weekly shop");
    assert_eq!(renamed.kind, CategoryKind::Income);
    assert_eq!(renamed.color, CategoryColor::Teal);
    assert_eq!(renamed.effective_color(), "teal");

    let recoloured = store
        .update_category(
            personal.id,
            CategoryChanges {
                custom_color: Some(Some(CustomColor::parse("#AA33CC").expect("valid hex"))),
                ..CategoryChanges::default()
            },
        )
        .await
        .expect("custom colour");
    assert_eq!(recoloured.effective_color(), "#aa33cc");
    assert_eq!(recoloured.color, CategoryColor::Teal);

    // Archiving hides it without deleting it.
    let archived = store.archive_category(groceries.id).await.expect("archive");
    assert!(archived.archived);
    assert!(
        store
            .archive_category(groceries.id)
            .await
            .expect("archive again")
            .archived
    );

    // Restoring brings it back, still with its id.
    let restored = store
        .unarchive_category(groceries.id)
        .await
        .expect("restore");
    assert!(!restored.archived);
    assert_eq!(restored.id, groceries.id);
    assert!(
        !store
            .unarchive_category(groceries.id)
            .await
            .expect("restore again")
            .archived
    );
    assert!(matches!(
        store
            .unarchive_category(CategoryId::from_u128(uuid::Uuid::now_v7().as_u128()))
            .await,
        Err(StoreError::NotFound)
    ));

    // A transaction keeps pointing at the category it was given.
    let account = store
        .create_account(checking(home, "Alice checking", None), alice)
        .await
        .expect("account");
    let booked = store
        .create_transaction(
            alice,
            NewTransaction {
                category: Some(groceries.id),
                ..manual(account.id, date(2026, 3, 1), -2_500, "Fake grocer")
            },
        )
        .await
        .expect("categorized transaction");
    assert_eq!(booked.category, Some(groceries.id));
    assert_eq!(booked.category_source, CategorySource::Manual);

    let cleared = store
        .set_transaction_category(alice, booked.id, None)
        .await
        .expect("clear");
    assert_eq!(cleared.category, None);
    assert_eq!(cleared.category_source, CategorySource::None);

    // Bob, granted write, still cannot pick Alice's personal category: the
    // store refuses it even when called directly.
    store
        .set_account_access(
            alice,
            AccountAccess {
                account_id: account.id,
                user_id: bob,
                permission: Permission::Write,
            },
        )
        .await
        .expect("share with bob");
    let refused = store
        .set_transaction_category(bob, booked.id, Some(personal.id))
        .await;
    assert!(matches!(refused, Err(StoreError::NotFound)), "{refused:?}");

    let reset = store
        .set_transaction_category(alice, booked.id, Some(personal.id))
        .await
        .expect("recategorize");
    assert_eq!(reset.category, Some(personal.id));

    // Promotion keeps the id and the transactions already pointing at it, and
    // only starts from a transaction that uses the category.
    let plain = store
        .create_transaction(
            alice,
            manual(account.id, date(2026, 3, 2), -1_000, "Fake uncategorized"),
        )
        .await
        .expect("plain transaction");
    let refused = store.promote_category(alice, personal.id, plain.id).await;
    assert!(matches!(refused, Err(StoreError::NotFound)), "{refused:?}");
    let promoted = store
        .promote_category(alice, personal.id, booked.id)
        .await
        .expect("promote");
    assert_eq!(promoted.id, personal.id);
    assert_eq!(promoted.scope, CategoryScope::Household);
    assert_eq!(
        store
            .get_transaction(booked.id)
            .await
            .expect("get")
            .expect("exists")
            .category,
        Some(personal.id)
    );
    assert!(matches!(
        store
            .promote_category(
                alice,
                CategoryId::from_u128(uuid::Uuid::now_v7().as_u128()),
                booked.id
            )
            .await,
        Err(StoreError::NotFound)
    ));

    // The store never deletes: the restored category still reads back.
    assert_eq!(
        store
            .get_category(groceries.id)
            .await
            .expect("get")
            .map(|category| category.archived),
        Some(false)
    );
}

async fn categorization_rules(store: Arc<dyn Store>) {
    let (home, alice, bob) = household(&*store).await;
    let groceries = store
        .create_category(NewCategory {
            household_id: home,
            scope: CategoryScope::Household,
            key: Some("groceries".to_owned()),
            name: "Groceries".to_owned(),
            kind: CategoryKind::Expense,
            color: CategoryColor::Pine,
            custom_color: None,
        })
        .await
        .expect("category");
    let account = store
        .create_account(checking(home, "Alice checking", None), alice)
        .await
        .expect("account");

    // A personal rule keeps its terms and mode.
    let rule = store
        .create_rule(NewCategorizationRule {
            household_id: home,
            scope: RuleScope::Personal(alice),
            category: groceries.id,
            terms: vec!["carrefour".to_owned(), "market".to_owned()],
            match_mode: RuleMatch::All,
            priority: 10,
        })
        .await
        .expect("rule");
    assert_eq!(rule.scope, RuleScope::Personal(alice));
    assert_eq!(rule.terms, vec!["carrefour", "market"]);
    assert_eq!(rule.match_mode, RuleMatch::All);
    assert_eq!(
        store.get_rule(rule.id).await.expect("get"),
        Some(rule.clone())
    );
    assert_eq!(store.list_rules(home).await.expect("list").len(), 1);

    let updated = store
        .update_rule(
            rule.id,
            RuleChanges {
                terms: Some(vec!["lidl".to_owned()]),
                priority: Some(20),
                match_mode: Some(RuleMatch::Any),
                ..RuleChanges::default()
            },
        )
        .await
        .expect("update");
    assert_eq!(updated.terms, vec!["lidl"]);
    assert_eq!(updated.priority, 20);
    assert_eq!(updated.match_mode, RuleMatch::Any);
    assert_eq!(updated.category, groceries.id);

    // Applying only touches uncategorized transactions, and only once.
    let plain = store
        .create_transaction(
            alice,
            manual(account.id, date(2026, 3, 1), -1_000, "LIDL PARIS"),
        )
        .await
        .expect("plain");
    let manual_row = store
        .create_transaction(
            alice,
            NewTransaction {
                category: Some(groceries.id),
                ..manual(account.id, date(2026, 3, 2), -2_000, "LIDL MANUAL")
            },
        )
        .await
        .expect("manual");
    assert_eq!(
        store
            .apply_rule(alice, rule.id, &[plain.id, manual_row.id])
            .await
            .expect("apply"),
        1,
        "the manual transaction is never overwritten"
    );
    let applied = store
        .get_transaction(plain.id)
        .await
        .expect("get")
        .expect("exists");
    assert_eq!(applied.category, Some(groceries.id));
    assert_eq!(applied.category_source, CategorySource::Rule);
    assert_eq!(
        store
            .get_transaction(manual_row.id)
            .await
            .expect("get")
            .expect("exists")
            .category_source,
        CategorySource::Manual
    );
    assert_eq!(
        store
            .apply_rule(alice, rule.id, &[plain.id])
            .await
            .expect("re-apply"),
        0
    );

    // A stale id list is re-checked inside the write: a rule edited to no
    // longer match changes nothing.
    let second = store
        .create_transaction(
            alice,
            manual(account.id, date(2026, 3, 3), -1_100, "LIDL ANNEXE"),
        )
        .await
        .expect("second plain");
    store
        .update_rule(
            rule.id,
            RuleChanges {
                terms: Some(vec!["carrefour".to_owned()]),
                ..RuleChanges::default()
            },
        )
        .await
        .expect("edit terms");
    assert_eq!(
        store
            .apply_rule(alice, rule.id, &[second.id])
            .await
            .expect("stale terms"),
        0
    );
    store
        .update_rule(
            rule.id,
            RuleChanges {
                terms: Some(vec!["lidl".to_owned()]),
                ..RuleChanges::default()
            },
        )
        .await
        .expect("restore terms");

    // Sharing the account suspends the personal rule: a stale apply list must
    // not leak its category onto a now-shared account.
    store
        .set_account_access(
            alice,
            AccountAccess {
                account_id: account.id,
                user_id: bob,
                permission: Permission::Read,
            },
        )
        .await
        .expect("share");
    assert_eq!(
        store
            .apply_rule(alice, rule.id, &[second.id])
            .await
            .expect("shared scope"),
        0
    );
    assert_eq!(
        store
            .get_transaction(second.id)
            .await
            .expect("get")
            .expect("exists")
            .category_source,
        CategorySource::None
    );

    // A shared-account rule applies to its writers only: Bob is read-only and
    // must not be able to apply it, even with a stale id list.
    let account_rule = store
        .create_rule(NewCategorizationRule {
            household_id: home,
            scope: RuleScope::Account(account.id),
            category: groceries.id,
            terms: vec!["lidl".to_owned()],
            match_mode: RuleMatch::Any,
            priority: 5,
        })
        .await
        .expect("account rule");
    assert_eq!(
        store
            .apply_rule(bob, account_rule.id, &[second.id])
            .await
            .expect("read-only apply"),
        0
    );
    assert_eq!(
        store
            .apply_rule(alice, account_rule.id, &[second.id])
            .await
            .expect("owner apply"),
        1
    );

    // Archiving the category deletes its rules, in the same write.
    store.archive_category(groceries.id).await.expect("archive");
    assert!(store.list_rules(home).await.expect("list").is_empty());
    assert_eq!(store.get_rule(rule.id).await.expect("get"), None);
    // Restoring the category never resurrects them.
    store
        .unarchive_category(groceries.id)
        .await
        .expect("restore");
    assert!(store.list_rules(home).await.expect("list").is_empty());
}

async fn ingestion_applies_rules(store: Arc<dyn Store>) {
    let (home, alice, bob) = household(&*store).await;
    let connection = store
        .create_connection(connection(home, alice))
        .await
        .expect("connection");
    let account = store
        .create_account(checking(home, "Alice checking", None), alice)
        .await
        .expect("account");
    let groceries = store
        .create_category(NewCategory {
            household_id: home,
            scope: CategoryScope::Household,
            key: Some("groceries".to_owned()),
            name: "Groceries".to_owned(),
            kind: CategoryKind::Expense,
            color: CategoryColor::Pine,
            custom_color: None,
        })
        .await
        .expect("category");
    let personal = store
        .create_rule(NewCategorizationRule {
            household_id: home,
            scope: RuleScope::Personal(alice),
            category: groceries.id,
            terms: vec!["carrefour".to_owned()],
            match_mode: RuleMatch::Any,
            priority: 10,
        })
        .await
        .expect("personal rule");
    let day = |d: u8| date(2026, 1, d);
    let now = at_micros(0);

    // The account is private to Alice: her personal rule applies.
    store
        .ingest_transactions(
            connection.id,
            account.id,
            vec![IncomingTransaction {
                label: "CB CARREFOUR MARKET".to_owned(),
                ..incoming(
                    Some(("bk-1", 0)),
                    day(10),
                    -1_500,
                    TransactionStatus::Booked,
                )
            }],
            day(1),
            day(31),
            now,
        )
        .await
        .expect("ingest");
    let stored = store.list_transactions(account.id, 10).await.expect("list");
    assert_eq!(stored[0].category, Some(groceries.id));
    assert_eq!(stored[0].category_source, CategorySource::Rule);

    // Once the account is shared, the personal rule stops applying to new
    // rows, and a rule bound to the account takes over while it is shared.
    store
        .set_account_access(
            alice,
            AccountAccess {
                account_id: account.id,
                user_id: bob,
                permission: Permission::Read,
            },
        )
        .await
        .expect("share");
    store
        .ingest_transactions(
            connection.id,
            account.id,
            vec![IncomingTransaction {
                label: "CB CARREFOUR CITY".to_owned(),
                ..incoming(Some(("bk-2", 0)), day(11), -800, TransactionStatus::Booked)
            }],
            day(1),
            day(31),
            now,
        )
        .await
        .expect("ingest shared");
    let shared_row = store
        .list_transactions(account.id, 10)
        .await
        .expect("list")
        .into_iter()
        .find(|transaction| transaction.remote_id.as_deref() == Some("bk-2"))
        .expect("row");
    assert_eq!(shared_row.category, None);
    assert_eq!(shared_row.category_source, CategorySource::None);

    store
        .create_rule(NewCategorizationRule {
            household_id: home,
            scope: RuleScope::Account(account.id),
            category: groceries.id,
            terms: vec!["carrefour".to_owned()],
            match_mode: RuleMatch::Any,
            priority: 5,
        })
        .await
        .expect("account rule");
    store
        .ingest_transactions(
            connection.id,
            account.id,
            vec![IncomingTransaction {
                label: "CB CARREFOUR CITY".to_owned(),
                ..incoming(Some(("bk-3", 0)), day(12), -900, TransactionStatus::Booked)
            }],
            day(1),
            day(31),
            now,
        )
        .await
        .expect("ingest shared with rule");
    let account_row = store
        .list_transactions(account.id, 10)
        .await
        .expect("list")
        .into_iter()
        .find(|transaction| transaction.remote_id.as_deref() == Some("bk-3"))
        .expect("row");
    assert_eq!(account_row.category, Some(groceries.id));
    assert_eq!(account_row.category_source, CategorySource::Rule);
    let _ = personal;
}

async fn booked_totals(store: Arc<dyn Store>) {
    let (home, alice, bob) = household(&*store).await;
    let busy = store
        .create_account(checking(home, "Alice checking", None), alice)
        .await
        .expect("busy");
    let quiet = store
        .create_account(checking(home, "Alice savings", None), alice)
        .await
        .expect("quiet");
    let other = store
        .create_account(checking(home, "Bob checking", None), bob)
        .await
        .expect("other");
    assert!(
        store.booked_totals(home).await.expect("empty").is_empty(),
        "no transactions, no totals"
    );

    // Extremes on both sides: the sum leaves the i64 range and must stay
    // exact (a plain SQL SUM would overflow).
    let booked = [i64::MAX, i64::MAX, 1, -42, i64::MIN, -1, i64::MAX];
    for (day, minor) in (1u8..).zip(booked) {
        store
            .create_transaction(
                alice,
                manual(busy.id, date(2026, 3, day), minor, "Fake entry"),
            )
            .await
            .expect("booked");
    }
    // Left out: a pending transaction and one in another currency.
    store
        .create_transaction(
            alice,
            NewTransaction {
                status: TransactionStatus::Pending,
                ..manual(busy.id, date(2026, 3, 20), 1_000, "Fake pending")
            },
        )
        .await
        .expect("pending");
    store
        .create_transaction(
            alice,
            NewTransaction {
                amount: Money::from_minor(5_000, Currency::USD),
                ..manual(busy.id, date(2026, 3, 21), 0, "Fake dollars")
            },
        )
        .await
        .expect("other currency");
    store
        .create_transaction(
            bob,
            manual(other.id, date(2026, 3, 1), -2_550, "Fake grocer"),
        )
        .await
        .expect("other account");

    let totals = store.booked_totals(home).await.expect("totals");
    let expected: i128 = booked.iter().copied().map(i128::from).sum();
    assert!(
        expected > i128::from(i64::MAX),
        "the test must overflow i64"
    );
    assert_eq!(totals.get(&busy.id), Some(&expected));
    assert_eq!(totals.get(&other.id), Some(&-2_550));
    assert_eq!(totals.get(&quiet.id), None, "no booked transaction");
    assert_eq!(totals.len(), 2);

    // Totals follow the account out.
    assert!(store.delete_account(alice, busy.id).await.expect("delete"));
    let totals = store.booked_totals(home).await.expect("after delete");
    assert_eq!(totals.len(), 1);
    assert_eq!(
        store
            .booked_totals(HouseholdId::from_u128(9))
            .await
            .expect("unknown household"),
        Default::default()
    );
}

async fn transfers(store: Arc<dyn Store>) {
    let (home, alice, bob) = household(&*store).await;
    let alice_private = store
        .create_account(checking(home, "Alice checking", None), alice)
        .await
        .expect("alice private");
    let bob_private = store
        .create_account(checking(home, "Bob checking", None), bob)
        .await
        .expect("bob private");
    let joint = store
        .create_account(checking(home, "Joint", None), alice)
        .await
        .expect("joint");
    store
        .set_account_access(
            alice,
            AccountAccess {
                account_id: joint.id,
                user_id: bob,
                permission: Permission::Write,
            },
        )
        .await
        .expect("share joint");
    let connection = store
        .create_connection(connection(home, alice))
        .await
        .expect("connection");
    let now = at_micros(0);
    let day = |d: u8| date(2026, 4, d);
    let ingest = |account_id: AccountId, rows: Vec<IncomingTransaction>| {
        let store = store.clone();
        async move {
            store
                .ingest_transactions(connection.id, account_id, rows, day(1), day(30), now)
                .await
                .expect("ingest");
        }
    };
    let only = |account_id: AccountId, remote: &str| {
        let store = store.clone();
        let remote = remote.to_owned();
        async move {
            store
                .list_transactions(account_id, 100)
                .await
                .expect("list")
                .into_iter()
                .find(|t| t.remote_id.as_deref() == Some(remote.as_str()))
                .expect("transaction")
        }
    };

    // Alice's bank moves 500.00 from her private account to the joint one;
    // the joint account books it two days later.
    ingest(
        alice_private.id,
        vec![incoming(
            Some(("out-1", 0)),
            day(10),
            -50_000,
            TransactionStatus::Booked,
        )],
    )
    .await;
    assert!(
        store
            .list_account_transfers(joint.id)
            .await
            .expect("none yet")
            .is_empty()
    );
    ingest(
        joint.id,
        vec![
            incoming(
                Some(("in-1", 0)),
                day(12),
                50_000,
                TransactionStatus::Booked,
            ),
            // Pending rows never pair.
            incoming(
                Some(("in-2", 0)),
                day(12),
                7_000,
                TransactionStatus::Pending,
            ),
        ],
    )
    .await;
    let out = only(alice_private.id, "out-1").await;
    let inflow = only(joint.id, "in-1").await;
    let expected = TransferLink {
        outflow: out.id,
        outflow_account: alice_private.id,
        inflow: inflow.id,
        inflow_account: joint.id,
    };
    assert_eq!(
        store.list_account_transfers(joint.id).await.expect("joint"),
        [expected]
    );
    assert_eq!(
        store
            .list_account_transfers(alice_private.id)
            .await
            .expect("private"),
        [expected]
    );
    assert!(
        store
            .list_account_transfers(bob_private.id)
            .await
            .expect("bob")
            .is_empty()
    );

    // A second copy of the same amount finds no free counterpart, and
    // re-ingesting changes nothing.
    ingest(
        bob_private.id,
        vec![incoming(
            Some(("out-2", 0)),
            day(11),
            -50_000,
            TransactionStatus::Booked,
        )],
    )
    .await;
    ingest(
        joint.id,
        vec![incoming(
            Some(("in-1", 0)),
            day(12),
            50_000,
            TransactionStatus::Booked,
        )],
    )
    .await;
    assert_eq!(
        store.list_account_transfers(joint.id).await.expect("joint"),
        [expected]
    );
    assert_eq!(store.detect_transfers(home).await.expect("detect"), 0);

    // A bank row on the joint account pairs with Bob's waiting outflow.
    ingest(
        joint.id,
        vec![
            incoming(
                Some(("in-1", 0)),
                day(12),
                50_000,
                TransactionStatus::Booked,
            ),
            incoming(
                Some(("in-5", 0)),
                day(11),
                50_000,
                TransactionStatus::Booked,
            ),
        ],
    )
    .await;
    let typed = only(joint.id, "in-5").await;
    let bob_out = only(bob_private.id, "out-2").await;
    assert_eq!(
        store
            .list_account_transfers(bob_private.id)
            .await
            .expect("bob"),
        [TransferLink {
            outflow: bob_out.id,
            outflow_account: bob_private.id,
            inflow: typed.id,
            inflow_account: joint.id,
        }]
    );

    // Bob's manual entry cannot probe Alice's private account: it never
    // pairs with an account one of its writers cannot see.
    ingest(
        alice_private.id,
        vec![incoming(
            Some(("in-3", 0)),
            day(20),
            12_345,
            TransactionStatus::Booked,
        )],
    )
    .await;
    store
        .create_transaction(bob, manual(joint.id, day(20), -12_345, "Fake probe"))
        .await
        .expect("probe");
    store
        .create_transaction(bob, manual(bob_private.id, day(20), -12_345, "Fake probe"))
        .await
        .expect("probe");
    assert_eq!(
        store
            .list_account_transfers(alice_private.id)
            .await
            .expect("alice")
            .len(),
        1
    );

    // Nor can anyone's entry on the joint account, since Bob writes there
    // too; Alice's entry on her own private account can.
    store
        .create_transaction(alice, manual(joint.id, day(21), -12_345, "Fake move"))
        .await
        .expect("alice on joint");
    assert_eq!(
        store
            .list_account_transfers(alice_private.id)
            .await
            .expect("alice")
            .len(),
        1
    );
    ingest(
        joint.id,
        vec![incoming(
            Some(("in-4", 0)),
            day(22),
            3_000,
            TransactionStatus::Booked,
        )],
    )
    .await;
    store
        .create_transaction(
            alice,
            manual(alice_private.id, day(22), -3_000, "Fake move"),
        )
        .await
        .expect("alice on private");
    assert_eq!(
        store
            .list_account_transfers(alice_private.id)
            .await
            .expect("alice")
            .len(),
        2
    );

    // Deleting an account deletes its transfers.
    assert_eq!(
        store
            .list_account_transfers(joint.id)
            .await
            .expect("joint")
            .len(),
        3
    );
    assert!(
        store
            .delete_account(bob, bob_private.id)
            .await
            .expect("delete")
    );
    assert_eq!(
        store
            .list_account_transfers(joint.id)
            .await
            .expect("joint")
            .len(),
        2
    );
    assert!(
        store
            .list_account_transfers(AccountId::from_u128(7))
            .await
            .expect("unknown")
            .is_empty()
    );
}

async fn budgets(store: Arc<dyn Store>) {
    let (home, alice, bob) = household(&*store).await;
    let joint = store
        .create_account(checking(home, "Joint checking", None), alice)
        .await
        .expect("joint");
    let dollars = store
        .create_account(
            NewAccount {
                household_id: home,
                kind: AccountKind::Checking,
                name: "Dollar wallet".to_owned(),
                iban: None,
                currency: Currency::USD,
                balance_minor: None,
            },
            alice,
        )
        .await
        .expect("dollar account");
    let savings = store
        .create_account(checking(home, "Savings", None), alice)
        .await
        .expect("savings");
    for account in [joint.id, dollars.id, savings.id] {
        store
            .set_account_access(
                alice,
                AccountAccess {
                    account_id: account,
                    user_id: bob,
                    permission: Permission::Read,
                },
            )
            .await
            .expect("share");
    }
    let courses = store
        .create_category(NewCategory {
            household_id: home,
            scope: CategoryScope::Household,
            key: None,
            name: "Courses".to_owned(),
            kind: CategoryKind::Expense,
            color: CategoryColor::Pine,
            custom_color: None,
        })
        .await
        .expect("category");
    let budget = store
        .create_budget(NewBudget {
            user_id: alice,
            category_id: courses.id,
            currency: Currency::EUR,
            limit_minor: 40_000,
        })
        .await
        .expect("budget");
    assert_eq!(budget.limit.amount_minor(), 40_000);

    let entry = |account_id, day, minor, status, currency| NewTransaction {
        account_id,
        booking_date: date(2026, 10, day),
        value_date: None,
        amount: Money::from_minor(minor, currency),
        label: "Fake entry".to_owned(),
        status,
        category: Some(courses.id),
    };
    for (day, minor) in [(1, -10_000), (15, -2_500)] {
        store
            .create_transaction(
                alice,
                entry(
                    joint.id,
                    day,
                    minor,
                    TransactionStatus::Booked,
                    Currency::EUR,
                ),
            )
            .await
            .expect("spending");
    }
    // Left out: income, pending, another currency, another month.
    for (day, minor, status, currency) in [
        (2, 5_000, TransactionStatus::Booked, Currency::EUR),
        (3, -9_000, TransactionStatus::Pending, Currency::EUR),
        (4, -1_000, TransactionStatus::Booked, Currency::USD),
        (20, -3_000, TransactionStatus::Booked, Currency::EUR),
    ] {
        let account = if currency == Currency::USD {
            dollars.id
        } else {
            joint.id
        };
        let booking = if day == 20 {
            NewTransaction {
                booking_date: date(2026, 11, 1),
                ..entry(account, 1, minor, status, currency)
            }
        } else {
            entry(account, day, minor, status, currency)
        };
        store
            .create_transaction(alice, booking)
            .await
            .expect("other entry");
    }

    // A paired internal transfer never counts: the joint-side debit and the
    // savings-side credit are both in the budget's category.
    for (account_id, day, minor) in [(joint.id, 5, -4_000), (savings.id, 6, 4_000)] {
        store
            .create_transaction(
                alice,
                entry(
                    account_id,
                    day,
                    minor,
                    TransactionStatus::Booked,
                    Currency::EUR,
                ),
            )
            .await
            .expect("transfer side");
    }
    assert_eq!(
        store
            .list_account_transfers(joint.id)
            .await
            .expect("paired")
            .len(),
        1,
        "the test needs a detected internal transfer"
    );

    let ids = [budget.id];
    let start = date(2026, 10, 1);
    let end = Some(date(2026, 11, 1));
    let accounts = [joint.id, dollars.id, savings.id];
    let spent = store
        .budget_spending(&ids, &accounts, start, end)
        .await
        .expect("spending");
    assert_eq!(spent.get(&budget.id), Some(&-12_500));

    assert_eq!(
        store
            .get_budget(alice, budget.id)
            .await
            .expect("get budget"),
        Some(budget.clone())
    );
    assert_eq!(
        store.get_budget(bob, budget.id).await.expect("not theirs"),
        None
    );
    let rows = store
        .list_budget_transactions(BudgetTransactionsQuery {
            user_id: alice,
            id: budget.id,
            account_ids: &accounts,
            start,
            end,
            after: None,
            limit: 100,
        })
        .await
        .expect("budget rows");
    assert_eq!(
        rows.iter()
            .map(|transaction| transaction.amount.amount_minor())
            .collect::<Vec<_>>(),
        vec![-2_500, -10_000],
        "booked negative rows of the budget's month, newest first"
    );
    let second_page = store
        .list_budget_transactions(BudgetTransactionsQuery {
            user_id: alice,
            id: budget.id,
            account_ids: &accounts,
            start,
            end,
            after: Some(TransactionCursor {
                booking_date: rows[0].booking_date,
                id: rows[0].id,
            }),
            limit: 1,
        })
        .await
        .expect("second page");
    assert_eq!(second_page.len(), 1);
    assert_eq!(second_page[0].amount.amount_minor(), -10_000);
    assert!(
        store
            .list_budget_transactions(BudgetTransactionsQuery {
                user_id: bob,
                id: budget.id,
                account_ids: &accounts,
                start,
                end,
                after: None,
                limit: 100,
            })
            .await
            .expect("not theirs")
            .is_empty(),
        "the store never lists another member's budget"
    );

    assert_eq!(
        store
            .list_budgets(alice)
            .await
            .expect("alice budgets")
            .len(),
        1
    );
    assert!(
        store
            .list_budgets(bob)
            .await
            .expect("bob budgets")
            .is_empty(),
        "budgets are personal"
    );

    let bob_budget = store
        .create_budget(NewBudget {
            user_id: bob,
            category_id: courses.id,
            currency: Currency::EUR,
            limit_minor: 20_000,
        })
        .await
        .expect("bob budget");
    let retyped = store
        .update_category(
            courses.id,
            CategoryChanges {
                kind: Some(CategoryKind::Income),
                ..Default::default()
            },
        )
        .await;
    assert!(
        matches!(retyped, Err(StoreError::CategoryInUse)),
        "{retyped:?}"
    );
    assert_eq!(
        store
            .get_category(courses.id)
            .await
            .expect("category")
            .expect("exists")
            .kind,
        CategoryKind::Expense,
        "the refused retype changed nothing"
    );
    let bob_spent = store
        .budget_spending(&[bob_budget.id], &[joint.id, dollars.id], start, end)
        .await
        .expect("bob spending");
    assert_eq!(
        bob_spent.get(&bob_budget.id),
        Some(&-12_500),
        "a shared account feeds every member's budget"
    );

    let duplicate = store
        .create_budget(NewBudget {
            user_id: alice,
            category_id: courses.id,
            currency: Currency::EUR,
            limit_minor: 1,
        })
        .await;
    assert!(
        matches!(duplicate, Err(StoreError::Conflict)),
        "{duplicate:?}"
    );

    let stolen = store.update_budget_limit(bob, budget.id, 1).await;
    assert!(matches!(stolen, Err(StoreError::NotFound)), "{stolen:?}");
    assert_eq!(
        store
            .update_budget_limit(alice, budget.id, 30_000)
            .await
            .expect("own budget")
            .limit
            .amount_minor(),
        30_000
    );

    assert!(
        !store
            .delete_budget(bob, budget.id)
            .await
            .expect("not theirs")
    );
    assert!(
        store
            .delete_budget(alice, budget.id)
            .await
            .expect("deleted")
    );
    assert!(!store.delete_budget(alice, budget.id).await.expect("gone"));
    assert!(
        store
            .delete_budget(bob, bob_budget.id)
            .await
            .expect("delete bob budget")
    );
    store
        .archive_category(courses.id)
        .await
        .expect("archive empty category");
    let archived = store
        .create_budget(NewBudget {
            user_id: alice,
            category_id: courses.id,
            currency: Currency::EUR,
            limit_minor: 1,
        })
        .await;
    assert!(
        matches!(archived, Err(StoreError::NotFound)),
        "{archived:?}"
    );
    store
        .unarchive_category(courses.id)
        .await
        .expect("restore category");
    assert_eq!(
        store
            .update_category(
                courses.id,
                CategoryChanges {
                    kind: Some(CategoryKind::Income),
                    ..Default::default()
                },
            )
            .await
            .expect("no budget left")
            .kind,
        CategoryKind::Income
    );
    let refused = store
        .create_budget(NewBudget {
            user_id: alice,
            category_id: courses.id,
            currency: Currency::EUR,
            limit_minor: 1,
        })
        .await;
    assert!(matches!(refused, Err(StoreError::NotFound)), "{refused:?}");
}

async fn q_date(store: Arc<dyn Store>) {
    let (home, alice, _) = household(&*store).await;
    let account = store
        .create_account(checking(home, "Alice checking", None), alice)
        .await
        .expect("account");
    for edge in [date(0, 1, 1), date(9999, 12, 31)] {
        let stored = store
            .create_transaction(alice, manual(account.id, edge, 1, "Edge"))
            .await
            .expect("edge years are storable");
        let fetched = store.get_transaction(stored.id).await.expect("get");
        assert_eq!(fetched.map(|t| t.booking_date), Some(edge));
    }
    for outside in [date(-1, 12, 31), date(10_000, 1, 1)] {
        let booking = store
            .create_transaction(alice, manual(account.id, outside, 1, "Out"))
            .await;
        assert!(
            matches!(booking, Err(StoreError::DateOutOfRange(d)) if d == outside),
            "{booking:?}"
        );
        let value = store
            .create_transaction(
                alice,
                NewTransaction {
                    value_date: Some(outside),
                    ..manual(account.id, date(2026, 1, 1), 1, "Out")
                },
            )
            .await;
        assert!(
            matches!(value, Err(StoreError::DateOutOfRange(_))),
            "{value:?}"
        );
    }
    assert_eq!(
        store
            .list_transactions(account.id, 10)
            .await
            .expect("list")
            .len(),
        2,
        "refused dates wrote nothing"
    );
}

async fn connections_and_sources(store: Arc<dyn Store>) {
    let (home, alice, bob) = household(&*store).await;
    let created = store
        .create_connection(connection(home, alice))
        .await
        .expect("connection");
    assert_eq!(created.household_id, home);
    assert_eq!(created.owner_user_id, alice);
    assert_eq!(created.connector_id, "fake-bank");
    assert_eq!(
        store.get_connection(created.id).await.expect("get"),
        Some(created.clone())
    );
    assert_eq!(
        store.list_connections(home).await.expect("list"),
        vec![created.clone()]
    );
    assert_eq!(
        store
            .get_connection(ConnectionId::from_u128(999))
            .await
            .expect("unknown"),
        None
    );

    // The owner must belong to the household.
    let foreign = store
        .create_connection(NewConnection {
            household_id: HouseholdId::from_u128(999),
            ..connection(home, alice)
        })
        .await;
    assert!(
        matches!(foreign, Err(StoreError::MissingReference)),
        "{foreign:?}"
    );

    // Sealed blobs round-trip untouched: storage never reads them.
    let secrets = store
        .connection_secrets(created.id)
        .await
        .expect("secrets")
        .expect("exists");
    assert_eq!(secrets.sealed_credentials, "sealed-fake-credentials");
    assert_eq!(secrets.sealed_session, None);
    assert!(
        store
            .set_connection_session(created.id, Some("sealed-session-1".to_owned()))
            .await
            .expect("session")
    );
    assert!(
        store
            .set_connection_credentials(created.id, "sealed-credentials-2".to_owned())
            .await
            .expect("credentials")
    );
    let secrets = store
        .connection_secrets(created.id)
        .await
        .expect("secrets")
        .expect("exists");
    assert_eq!(secrets.sealed_credentials, "sealed-credentials-2");
    assert_eq!(secrets.sealed_session.as_deref(), Some("sealed-session-1"));
    assert!(
        !store
            .set_connection_session(ConnectionId::from_u128(998), None)
            .await
            .expect("unknown")
    );

    // The consent expiry the bank announces: stored in the clear (a date,
    // not a secret), replaced on each login, cleared when nothing is
    // announced any more.
    assert_eq!(
        store
            .connection_consent_expiry(created.id)
            .await
            .expect("expiry"),
        None,
        "nothing announced at creation"
    );
    // Microsecond precision is what both backends keep: nanoseconds are
    // truncated on write.
    let expires = Utc
        .timestamp_opt(1_800_000_000 + 3_600, 999_999_999)
        .single()
        .expect("valid instant");
    let stored = Utc
        .timestamp_opt(1_800_000_000 + 3_600, 999_999_000)
        .single()
        .expect("valid instant");
    assert!(
        store
            .set_connection_consent_expiry(created.id, Some(expires))
            .await
            .expect("set expiry")
    );
    assert_eq!(
        store
            .connection_consent_expiry(created.id)
            .await
            .expect("expiry"),
        Some(stored),
        "a date, stored to the microsecond on both backends"
    );
    // A later login replaces it.
    let renewed = Utc
        .timestamp_opt(1_800_000_000 + 7_200, 0)
        .single()
        .expect("valid instant");
    assert!(
        store
            .set_connection_consent_expiry(created.id, Some(renewed))
            .await
            .expect("renew expiry")
    );
    assert_eq!(
        store
            .connection_consent_expiry(created.id)
            .await
            .expect("expiry"),
        Some(renewed)
    );
    assert!(
        store
            .set_connection_consent_expiry(created.id, None)
            .await
            .expect("clear expiry")
    );
    assert_eq!(
        store
            .connection_consent_expiry(created.id)
            .await
            .expect("expiry"),
        None
    );
    assert!(
        !store
            .set_connection_consent_expiry(ConnectionId::from_u128(998), None)
            .await
            .expect("unknown")
    );
    assert_eq!(
        store
            .connection_consent_expiry(ConnectionId::from_u128(998))
            .await
            .expect("unknown"),
        None
    );

    // Account sources: keyed by the bank's account id within the
    // connection, so a second sync updates one row.
    let account = store
        .create_account(checking(home, "Alice checking", None), alice)
        .await
        .expect("account");
    let source = NewAccountSource {
        account_id: account.id,
        connection_id: created.id,
        remote_account_id: "CHK-001".to_owned(),
        authoritative: true,
        state: SourceState::Active,
    };
    let stored = store
        .upsert_account_source(source.clone())
        .await
        .expect("source");
    assert_eq!(stored.account_id, account.id);
    assert!(stored.authoritative);
    assert_eq!(stored.state, SourceState::Active);
    let updated = store
        .upsert_account_source(NewAccountSource {
            state: SourceState::PendingClaim,
            ..source.clone()
        })
        .await
        .expect("update");
    assert_eq!(updated.id, stored.id, "same bank account, same row");
    assert_eq!(updated.state, SourceState::PendingClaim);
    assert_eq!(
        store
            .list_connection_sources(created.id)
            .await
            .expect("sources"),
        vec![updated]
    );
    assert_eq!(
        store
            .list_account_sources(account.id)
            .await
            .expect("sources"),
        vec![updated]
    );

    // The authoritative flag moves with the newest source, one per account.
    let second = store
        .create_connection(connection(home, bob))
        .await
        .expect("second connection");
    store
        .upsert_account_source(NewAccountSource {
            connection_id: second.id,
            ..source.clone()
        })
        .await
        .expect("second source");
    let first = store
        .list_connection_sources(created.id)
        .await
        .expect("first")
        .pop()
        .expect("exists");
    assert!(!first.authoritative, "only one authoritative source");
    let sources = store
        .list_account_sources(account.id)
        .await
        .expect("sources");
    assert_eq!(sources.len(), 2);
    assert_eq!(sources.iter().filter(|s| s.authoritative).count(), 1);

    // A source needs both the account and the connection in one household.
    let orphan = store
        .upsert_account_source(NewAccountSource {
            account_id: AccountId::from_u128(997),
            ..source
        })
        .await;
    assert!(
        matches!(orphan, Err(StoreError::MissingReference)),
        "an orphan source is refused"
    );
}

async fn bank_applications(store: Arc<dyn Store>) {
    let (home, alice, bob) = household(&*store).await;
    let application = store
        .create_bank_application(NewBankApplication {
            household_id: home,
            owner_user_id: alice,
            connector_id: "enable-banking".to_owned(),
            name: "Family application".to_owned(),
            sealed_credentials: "sealed-application-1".to_owned(),
        })
        .await
        .expect("application");
    assert_eq!(application.household_id, home);
    assert_eq!(application.owner_user_id, alice);
    assert_eq!(application.connector_id, "enable-banking");
    assert_eq!(application.name, "Family application");
    assert_eq!(
        store
            .get_bank_application(application.id)
            .await
            .expect("get"),
        Some(application.clone())
    );
    // Applications are listed per owner: another member sees none.
    assert_eq!(
        store
            .list_bank_applications(home, alice)
            .await
            .expect("list"),
        vec![application.clone()]
    );
    assert_eq!(
        store
            .list_bank_applications(home, bob)
            .await
            .expect("other owner"),
        Vec::new()
    );
    assert_eq!(
        store
            .bank_application_secrets(application.id)
            .await
            .expect("secrets")
            .map(|secrets| secrets.sealed_credentials),
        Some("sealed-application-1".to_owned())
    );
    assert!(
        store
            .set_bank_application_credentials(application.id, "sealed-application-2".to_owned())
            .await
            .expect("replace")
    );
    assert_eq!(
        store
            .bank_application_secrets(application.id)
            .await
            .expect("secrets")
            .map(|secrets| secrets.sealed_credentials),
        Some("sealed-application-2".to_owned())
    );

    // The owner must belong to the household.
    let foreign = store
        .create_bank_application(NewBankApplication {
            household_id: HouseholdId::from_u128(999),
            ..NewBankApplication {
                household_id: home,
                owner_user_id: alice,
                connector_id: "enable-banking".to_owned(),
                name: "Foreign".to_owned(),
                sealed_credentials: "sealed".to_owned(),
            }
        })
        .await;
    assert!(
        matches!(foreign, Err(StoreError::MissingReference)),
        "{foreign:?}"
    );

    // A connection references at most one application, and an application
    // still used cannot be deleted.
    let connection = store
        .create_connection(connection(home, alice))
        .await
        .expect("connection");
    assert_eq!(
        store
            .connection_application(connection.id)
            .await
            .expect("none"),
        None
    );
    assert!(
        store
            .set_connection_application(connection.id, Some(application.id))
            .await
            .expect("link")
    );
    assert_eq!(
        store
            .connection_application(connection.id)
            .await
            .expect("linked"),
        Some(application.id)
    );
    assert_eq!(
        store
            .connections_for_application(application.id)
            .await
            .expect("connections"),
        vec![connection.clone()]
    );
    assert!(
        !store
            .delete_bank_application(alice, application.id)
            .await
            .expect("in use")
    );
    assert!(
        store
            .set_connection_application(connection.id, None)
            .await
            .expect("unlink")
    );
    assert!(
        store
            .delete_bank_application(alice, application.id)
            .await
            .expect("delete")
    );
    assert_eq!(
        store
            .get_bank_application(application.id)
            .await
            .expect("gone"),
        None
    );
    assert!(
        !store
            .delete_bank_application(bob, BankApplicationId::from_u128(999))
            .await
            .expect("unknown")
    );
}

async fn account_claims(store: Arc<dyn Store>) {
    let (home, alice, bob) = household(&*store).await;
    let alice_account = store
        .create_account(
            checking(
                home,
                "Alice checking",
                Some("FR76 0000 0000 0000 0000 0000 123"),
            ),
            alice,
        )
        .await
        .expect("account");
    let iban = "FR7600000000000000000000123";

    // A claim is keyed on the normalized IBAN and stays pending until the
    // account's owner decides.
    let claim = store
        .create_account_claim(NewAccountClaim {
            household_id: home,
            iban: "fr76 0000 0000 0000 0000 0000 123".to_owned(),
            requester_user_id: bob,
            target_account_id: Some(alice_account.id),
        })
        .await
        .expect("claim");
    assert_eq!(claim.iban, iban);
    assert_eq!(claim.requester_user_id, bob);
    assert_eq!(claim.target_account_id, Some(alice_account.id));
    assert_eq!(claim.status, ClaimStatus::Pending);
    assert_eq!(claim.decided_at, None);

    // A second sync returns the same row, whatever target it reports.
    let again = store
        .create_account_claim(NewAccountClaim {
            household_id: home,
            iban: iban.to_owned(),
            requester_user_id: bob,
            target_account_id: None,
        })
        .await
        .expect("idempotent claim");
    assert_eq!(again.id, claim.id);
    assert_eq!(
        again.target_account_id,
        Some(alice_account.id),
        "the first target stands"
    );

    // A blank IBAN or a foreign target is refused.
    let blank = store
        .create_account_claim(NewAccountClaim {
            household_id: home,
            iban: "   ".to_owned(),
            requester_user_id: bob,
            target_account_id: None,
        })
        .await;
    assert!(
        matches!(blank, Err(StoreError::InvalidIngestion(_))),
        "a blank IBAN is refused"
    );
    let foreign = store
        .create_account_claim(NewAccountClaim {
            household_id: home,
            iban: "FR7600000000000000000000999".to_owned(),
            requester_user_id: bob,
            target_account_id: Some(AccountId::from_u128(997)),
        })
        .await;
    assert!(
        matches!(foreign, Err(StoreError::MissingReference)),
        "a target outside the household is refused"
    );
    let unknown_member = store
        .create_account_claim(NewAccountClaim {
            household_id: home,
            iban: "FR7600000000000000000000998".to_owned(),
            requester_user_id: unknown_user(),
            target_account_id: None,
        })
        .await;
    assert!(
        matches!(unknown_member, Err(StoreError::MissingReference)),
        "an unknown member is refused"
    );

    // Lookups ignore spaces and case.
    assert_eq!(
        store.get_account_claim(claim.id).await.expect("get"),
        Some(claim.clone())
    );
    assert_eq!(
        store
            .get_account_claim(AccountClaimId::from_u128(999))
            .await
            .expect("unknown"),
        None
    );
    assert_eq!(
        store
            .account_claim_for_iban(home, "fr76 0000 0000 0000 0000 0000 123", bob)
            .await
            .expect("by iban")
            .map(|found| found.id),
        Some(claim.id)
    );
    assert_eq!(
        store
            .account_claim_for_iban(home, iban, alice)
            .await
            .expect("other requester"),
        None
    );
    assert_eq!(
        store
            .accounts_with_iban(home, "fr7600000000000000000000123")
            .await
            .expect("accounts"),
        vec![alice_account.id]
    );
    assert!(
        store
            .accounts_with_iban(HouseholdId::from_u128(999), iban)
            .await
            .expect("other household")
            .is_empty()
    );

    // The claimant sees their own claims; the owner sees the claims on the
    // accounts they own.
    assert_eq!(
        store
            .list_account_claims_for_requester(home, bob)
            .await
            .expect("requester"),
        vec![claim.clone()]
    );
    assert!(
        store
            .list_account_claims_for_requester(home, alice)
            .await
            .expect("own")
            .is_empty()
    );
    assert_eq!(
        store
            .list_account_claims_for_owner(home, alice)
            .await
            .expect("owner"),
        vec![claim.clone()]
    );
    assert!(
        store
            .list_account_claims_for_owner(home, bob)
            .await
            .expect("not an owner")
            .is_empty()
    );

    // Recording a claim and its connection's source is one atomic step.
    let other = store
        .create_account(
            checking(
                home,
                "Alice savings",
                Some("FR76 0000 0000 0000 0000 0000 456"),
            ),
            alice,
        )
        .await
        .expect("second account");
    let bob_connection = store
        .create_connection(connection(home, bob))
        .await
        .expect("connection");
    let other_iban = "FR7600000000000000000000456";
    let record = NewAccountClaim {
        household_id: home,
        iban: other_iban.to_owned(),
        requester_user_id: bob,
        target_account_id: Some(other.id),
    };
    assert_eq!(
        store
            .record_account_claim(record.clone(), bob_connection.id, "CHK-042", at_micros(5))
            .await
            .expect("record"),
        ClaimDisposition::Pending
    );
    let movable = store
        .account_claim_for_iban(home, other_iban, bob)
        .await
        .expect("claim")
        .expect("exists");
    assert_eq!(movable.target_account_id, Some(other.id));
    assert_eq!(movable.status, ClaimStatus::Pending);
    let pending_source = store
        .connection_source(bob_connection.id, "CHK-042")
        .await
        .expect("source")
        .expect("exists");
    assert_eq!(pending_source.state, SourceState::PendingClaim);
    assert!(!pending_source.authoritative);
    // Re-recording is idempotent and keeps one source.
    assert_eq!(
        store
            .record_account_claim(record.clone(), bob_connection.id, "CHK-042", at_micros(6))
            .await
            .expect("again"),
        ClaimDisposition::Pending
    );
    assert_eq!(
        store
            .list_connection_sources(bob_connection.id)
            .await
            .expect("sources")
            .len(),
        1
    );

    // Only the account's owner decides: Bob holds no grant yet.
    assert!(matches!(
        store
            .refuse_account_claim(bob, movable.id, at_micros(10))
            .await,
        Err(StoreError::NotFound)
    ));
    assert!(matches!(
        store
            .accept_account_claim(bob, movable.id, Permission::Read, at_micros(10))
            .await,
        Err(StoreError::NotFound)
    ));

    // Accepting grants the access, activates the claimant's source (non
    // authoritative) and settles the claim, in one go.
    assert!(
        store
            .accept_account_claim(alice, movable.id, Permission::Read, at_micros(20))
            .await
            .expect("accept")
    );
    let accepted = store
        .get_account_claim(movable.id)
        .await
        .expect("get")
        .expect("exists");
    assert_eq!(accepted.status, ClaimStatus::Accepted);
    assert_eq!(accepted.decided_at, Some(at_micros(20)));
    assert!(
        !store
            .accept_account_claim(alice, movable.id, Permission::Read, at_micros(21))
            .await
            .expect("accepted twice"),
        "an accepted claim is a no-op"
    );
    assert!(matches!(
        store
            .refuse_account_claim(alice, movable.id, at_micros(22))
            .await,
        Err(StoreError::Conflict)
    ));
    let activated = store
        .connection_source(bob_connection.id, "CHK-042")
        .await
        .expect("source")
        .expect("exists");
    assert_eq!(activated.state, SourceState::Active);
    assert!(
        !activated.authoritative,
        "the owner's source keeps authority"
    );

    // Recording an accepted claim writes an active source at once, so a sync
    // can never quarantine it again.
    let second_connection = store
        .create_connection(connection(home, bob))
        .await
        .expect("second connection");
    assert_eq!(
        store
            .record_account_claim(
                record.clone(),
                second_connection.id,
                "CHK-043",
                at_micros(23)
            )
            .await
            .expect("accepted"),
        ClaimDisposition::Active
    );
    let second_source = store
        .connection_source(second_connection.id, "CHK-043")
        .await
        .expect("source")
        .expect("exists");
    assert_eq!(second_source.state, SourceState::Active);
    assert!(!second_source.authoritative);

    // Accepting never downgrades a grant the requester already holds.
    let third = store
        .create_account(
            checking(
                home,
                "Alice joint",
                Some("FR76 0000 0000 0000 0000 0000 789"),
            ),
            alice,
        )
        .await
        .expect("third account");
    store
        .set_account_access(
            alice,
            AccountAccess {
                account_id: third.id,
                user_id: bob,
                permission: Permission::Write,
            },
        )
        .await
        .expect("write grant");
    let third_claim = store
        .create_account_claim(NewAccountClaim {
            household_id: home,
            iban: "FR7600000000000000000000789".to_owned(),
            requester_user_id: bob,
            target_account_id: Some(third.id),
        })
        .await
        .expect("third claim");
    store
        .accept_account_claim(alice, third_claim.id, Permission::Read, at_micros(24))
        .await
        .expect("accept read");
    assert_eq!(
        store
            .list_account_access(third.id)
            .await
            .expect("access")
            .into_iter()
            .find(|access| access.user_id == bob)
            .map(|access| access.permission),
        Some(Permission::Write),
        "a stronger grant is preserved"
    );

    // A refusal is durable: recording it again writes nothing.
    let fourth = store
        .create_account(
            checking(
                home,
                "Alice refused",
                Some("FR76 0000 0000 0000 0000 0000 321"),
            ),
            alice,
        )
        .await
        .expect("fourth account");
    let fourth_claim = store
        .create_account_claim(NewAccountClaim {
            household_id: home,
            iban: "FR7600000000000000000000321".to_owned(),
            requester_user_id: bob,
            target_account_id: Some(fourth.id),
        })
        .await
        .expect("fourth claim");
    assert!(
        store
            .refuse_account_claim(alice, fourth_claim.id, at_micros(30))
            .await
            .expect("refuse")
    );
    assert!(
        !store
            .refuse_account_claim(alice, fourth_claim.id, at_micros(31))
            .await
            .expect("refused twice"),
        "a refusal is idempotent"
    );
    assert_eq!(
        store
            .record_account_claim(
                NewAccountClaim {
                    household_id: home,
                    iban: "FR7600000000000000000000321".to_owned(),
                    requester_user_id: bob,
                    target_account_id: Some(fourth.id),
                },
                bob_connection.id,
                "CHK-044",
                at_micros(32),
            )
            .await
            .expect("refused record"),
        ClaimDisposition::Refused
    );
    assert_eq!(
        store
            .connection_source(bob_connection.id, "CHK-044")
            .await
            .expect("source"),
        None,
        "a refusal writes no source"
    );

    // A plain share after a refusal is an agreement: the claim becomes
    // accepted and the pending source activates.
    store
        .upsert_account_source(NewAccountSource {
            account_id: fourth.id,
            connection_id: bob_connection.id,
            remote_account_id: "CHK-045".to_owned(),
            authoritative: false,
            state: SourceState::PendingClaim,
        })
        .await
        .expect("pending source");
    store
        .set_account_access(
            alice,
            AccountAccess {
                account_id: fourth.id,
                user_id: bob,
                permission: Permission::Read,
            },
        )
        .await
        .expect("share after refusal");
    let settled = store
        .get_account_claim(fourth_claim.id)
        .await
        .expect("get")
        .expect("exists");
    assert_eq!(settled.status, ClaimStatus::Accepted);
    assert_eq!(
        store
            .connection_source(bob_connection.id, "CHK-045")
            .await
            .expect("source")
            .expect("exists")
            .state,
        SourceState::Active
    );

    // Deleting a target cancels a pending or accepted claim (the decision
    // died with the account) but keeps a refusal.
    store
        .delete_account(alice, fourth.id)
        .await
        .expect("delete");
    let cancelled = store
        .get_account_claim(fourth_claim.id)
        .await
        .expect("get")
        .expect("exists");
    assert_eq!(cancelled.status, ClaimStatus::Cancelled);
    assert_eq!(cancelled.target_account_id, None);
    assert!(
        store
            .list_account_claims_for_owner(home, alice)
            .await
            .expect("owner")
            .iter()
            .all(|claim| claim.id != fourth_claim.id),
        "a cancelled claim has nothing to decide"
    );

    let fifth = store
        .create_account(
            checking(
                home,
                "Alice refused too",
                Some("FR76 0000 0000 0000 0000 0000 654"),
            ),
            alice,
        )
        .await
        .expect("fifth account");
    let fifth_claim = store
        .create_account_claim(NewAccountClaim {
            household_id: home,
            iban: "FR7600000000000000000000654".to_owned(),
            requester_user_id: bob,
            target_account_id: Some(fifth.id),
        })
        .await
        .expect("fifth claim");
    store
        .refuse_account_claim(alice, fifth_claim.id, at_micros(40))
        .await
        .expect("refuse fifth");
    store
        .delete_account(alice, fifth.id)
        .await
        .expect("delete fifth");
    let refused = store
        .get_account_claim(fifth_claim.id)
        .await
        .expect("get")
        .expect("exists");
    assert_eq!(refused.status, ClaimStatus::Refused);
    assert_eq!(refused.target_account_id, None);
    assert_eq!(refused.decided_at, Some(at_micros(40)));

    // A cancelled claim reopens as pending when the IBAN comes back.
    let sixth = store
        .create_account(
            checking(
                home,
                "Alice again",
                Some("FR76 0000 0000 0000 0000 0000 321"),
            ),
            alice,
        )
        .await
        .expect("sixth account");
    assert_eq!(
        store
            .record_account_claim(
                NewAccountClaim {
                    household_id: home,
                    iban: "FR7600000000000000000000321".to_owned(),
                    requester_user_id: bob,
                    target_account_id: Some(sixth.id),
                },
                bob_connection.id,
                "CHK-046",
                at_micros(50),
            )
            .await
            .expect("reopen"),
        ClaimDisposition::Pending
    );
    let reopened = store
        .get_account_claim(fourth_claim.id)
        .await
        .expect("get")
        .expect("exists");
    assert_eq!(reopened.status, ClaimStatus::Pending);
    assert_eq!(reopened.target_account_id, Some(sixth.id));
    assert_eq!(reopened.decided_at, None);
}

/// An acceptance and a discovery race: whichever transaction runs first, the
/// source must never end up quarantined behind an accepted claim.
async fn concurrent_accept_and_record(store: Arc<dyn Store>) {
    let (home, alice, bob) = household(&*store).await;
    let account = store
        .create_account(
            checking(
                home,
                "Alice checking",
                Some("FR76 0000 0000 0000 0000 0000 123"),
            ),
            alice,
        )
        .await
        .expect("account");
    let connection = store
        .create_connection(connection(home, bob))
        .await
        .expect("connection");
    let claim = NewAccountClaim {
        household_id: home,
        iban: "FR7600000000000000000000123".to_owned(),
        requester_user_id: bob,
        target_account_id: Some(account.id),
    };
    assert_eq!(
        store
            .record_account_claim(claim.clone(), connection.id, "CHK-777", at_micros(1))
            .await
            .expect("record"),
        ClaimDisposition::Pending
    );
    let pending = store
        .account_claim_for_iban(home, "FR7600000000000000000000123", bob)
        .await
        .expect("claim")
        .expect("exists");

    let (accepted, recorded) = tokio::join!(
        store.accept_account_claim(alice, pending.id, Permission::Read, at_micros(2)),
        store.record_account_claim(claim, connection.id, "CHK-777", at_micros(2)),
    );
    accepted.expect("accept");
    recorded.expect("record");

    let claim = store
        .get_account_claim(pending.id)
        .await
        .expect("get")
        .expect("exists");
    assert_eq!(claim.status, ClaimStatus::Accepted);
    assert_eq!(
        store
            .connection_source(connection.id, "CHK-777")
            .await
            .expect("source")
            .expect("exists")
            .state,
        SourceState::Active,
        "an accepted claim is never quarantined again"
    );
}

/// Timestamps used by the sync contracts: microsecond precision, like the
/// store keeps them.
fn at_micros(seconds: i64) -> Timestamp {
    Utc.timestamp_opt(1_800_000_000 + seconds, 123_456_000)
        .single()
        .expect("valid instant")
}

async fn sync_jobs(store: Arc<dyn Store>) {
    let (home, alice, bob) = household(&*store).await;
    let connection = store
        .create_connection(connection(home, alice))
        .await
        .expect("connection");
    let created = store
        .ensure_sync_job(job(home, connection.id))
        .await
        .expect("job");
    assert_eq!(created.status, SyncJobStatus::Queued);
    assert_eq!(created.attempts, 0);
    assert_eq!(
        store.get_sync_job(created.id).await.expect("get"),
        Some(created.clone())
    );

    // A second trigger finds the active job instead of creating another,
    // whatever asked for it.
    let same = store
        .ensure_sync_job(NewSyncJob {
            requested_by: Some(alice),
            trigger: SyncTriggerKind::Mcp,
            ..job(home, connection.id)
        })
        .await
        .expect("same job");
    assert_eq!(same.id, created.id);
    assert_eq!(
        store
            .active_sync_job(connection.id)
            .await
            .expect("active")
            .map(|j| j.id),
        Some(created.id)
    );

    // One worker claims it for a lease; nothing else is due meanwhile.
    let now = at_micros(0);
    let lease = store
        .claim_due_sync_job("worker-1", now, at_micros(30))
        .await
        .expect("claim")
        .expect("due");
    assert_eq!(lease.job.id, created.id);
    assert_eq!(lease.token, 1);
    assert_eq!(lease.job.status, SyncJobStatus::Running);
    assert_eq!(lease.job.attempts, 1);
    assert!(
        store
            .claim_due_sync_job("worker-2", at_micros(1), at_micros(31))
            .await
            .expect("claim")
            .is_none(),
        "a live lease cannot be stolen"
    );

    // A stale fencing token can neither renew nor finish.
    let stale = SyncJobLease {
        token: lease.token + 1,
        ..lease.clone()
    };
    assert!(
        !store
            .renew_sync_job_lease(&stale, at_micros(60))
            .await
            .expect("stale renew")
    );
    assert!(
        store
            .renew_sync_job_lease(&lease, at_micros(60))
            .await
            .expect("renew")
    );
    assert!(
        !store
            .finish_sync_job(&stale, SyncJobOutcome::Succeeded, at_micros(61))
            .await
            .expect("stale finish")
    );
    assert!(
        store
            .finish_sync_job(&lease, SyncJobOutcome::Succeeded, at_micros(61))
            .await
            .expect("finish")
    );
    let done = store
        .get_sync_job(created.id)
        .await
        .expect("get")
        .expect("exists");
    assert_eq!(done.status, SyncJobStatus::Succeeded);
    assert!(done.finished_at.is_some());

    // A terminal job no longer occupies the connection.
    let retried = store
        .ensure_sync_job(job(home, connection.id))
        .await
        .expect("new job");
    assert_ne!(retried.id, created.id);
    let lease = store
        .claim_due_sync_job("worker-1", at_micros(70), at_micros(100))
        .await
        .expect("claim")
        .expect("due");
    assert!(
        store
            .finish_sync_job(
                &lease,
                SyncJobOutcome::Retry { at: at_micros(200) },
                at_micros(80)
            )
            .await
            .expect("retry")
    );
    assert!(
        store
            .claim_due_sync_job("worker-2", at_micros(199), at_micros(229))
            .await
            .expect("early")
            .is_none(),
        "a retry waits for its instant"
    );
    let again = store
        .claim_due_sync_job("worker-2", at_micros(200), at_micros(230))
        .await
        .expect("due again")
        .expect("retry");
    assert_eq!(again.job.attempts, 2);

    // An expired lease frees the job for another worker, which fences the
    // first one out.
    let third = store
        .claim_due_sync_job("worker-3", at_micros(231), at_micros(261))
        .await
        .expect("reclaim")
        .expect("expired lease");
    assert_eq!(third.token, again.token + 1);
    assert!(
        !store
            .finish_sync_job(&again, SyncJobOutcome::Succeeded, at_micros(232))
            .await
            .expect("stale worker")
    );
    assert!(
        store
            .finish_sync_job(&third, SyncJobOutcome::NeedsUserAction, at_micros(233))
            .await
            .expect("needs action")
    );

    // NeedsUserAction stays active: only the owner may resume that same job.
    let waiting = store
        .active_sync_job(connection.id)
        .await
        .expect("active")
        .expect("waiting");
    assert_eq!(waiting.status, SyncJobStatus::NeedsUserAction);
    assert_eq!(waiting.id, retried.id);
    assert!(
        matches!(
            store
                .resume_sync_job(bob, connection.id, at_micros(234))
                .await,
            Err(StoreError::NotFound)
        ),
        "another member learns nothing"
    );
    assert!(matches!(
        store
            .resume_sync_job(UserId::from_u128(996), connection.id, at_micros(234))
            .await,
        Err(StoreError::NotFound)
    ));
    let resumed = store
        .resume_sync_job(alice, connection.id, at_micros(234))
        .await
        .expect("resume");
    assert_eq!(resumed.id, waiting.id);
    assert_eq!(resumed.status, SyncJobStatus::Queued);
    assert_eq!(resumed.trigger, SyncTriggerKind::UserInteractive);
    assert_eq!(
        resumed.attempts, 0,
        "the owner's retry starts a fresh budget"
    );
    // A queued job can be taken over again (idempotent), but a running one
    // cannot: its login context is already fixed.
    let again = store
        .resume_sync_job(alice, connection.id, at_micros(235))
        .await
        .expect("take over a queued job");
    assert_eq!(again.id, waiting.id);
    assert_eq!(again.trigger, SyncTriggerKind::UserInteractive);
    let running = store
        .claim_due_sync_job("worker-4", at_micros(236), at_micros(266))
        .await
        .expect("claim")
        .expect("due");
    assert!(
        matches!(
            store
                .resume_sync_job(alice, connection.id, at_micros(237))
                .await,
            Err(StoreError::Conflict)
        ),
        "a running job cannot turn interactive mid-flight"
    );
    assert!(
        store
            .finish_sync_job(&running, SyncJobOutcome::Succeeded, at_micros(238))
            .await
            .expect("finish")
    );
}

/// Two triggers at the same time: exactly one active job per connection.
async fn concurrent_sync_job(store: Arc<dyn Store>) {
    let (home, alice, _) = household(&*store).await;
    let connection = store
        .create_connection(connection(home, alice))
        .await
        .expect("connection");
    let mut tasks = Vec::new();
    for _ in 0..8 {
        let store = Arc::clone(&store);
        let connection_id = connection.id;
        tasks.push(tokio::spawn(async move {
            store
                .ensure_sync_job(NewSyncJob {
                    connection_id,
                    household_id: home,
                    requested_by: None,
                    trigger: SyncTriggerKind::Scheduled,
                })
                .await
                .map(|job| job.id)
        }));
    }
    let mut ids = Vec::new();
    for task in tasks {
        ids.push(task.await.expect("task").expect("job"));
    }
    ids.dedup();
    assert_eq!(ids.len(), 1, "exactly one active job: {ids:?}");
}

async fn sync_schedules(store: Arc<dyn Store>) {
    let (home, alice, _) = household(&*store).await;
    let connection = store
        .create_connection(connection(home, alice))
        .await
        .expect("connection");
    assert!(
        store
            .due_sync_schedule(at_micros(0))
            .await
            .expect("none")
            .is_none()
    );
    let schedule = SyncSchedule {
        connection_id: connection.id,
        interval_seconds: 21_600,
        next_run_at: at_micros(100),
        enabled: true,
    };
    assert_eq!(
        store.set_sync_schedule(schedule).await.expect("set"),
        schedule
    );
    assert!(
        store
            .due_sync_schedule(at_micros(99))
            .await
            .expect("early")
            .is_none()
    );
    assert_eq!(
        store.due_sync_schedule(at_micros(100)).await.expect("due"),
        Some(schedule)
    );
    // Setting it again replaces the row rather than adding one.
    assert!(
        store
            .set_sync_schedule(SyncSchedule {
                next_run_at: at_micros(50),
                ..schedule
            })
            .await
            .expect("replace")
            .next_run_at
            == at_micros(50)
    );
    assert!(
        store
            .advance_sync_schedule(connection.id, at_micros(200))
            .await
            .expect("advance")
    );
    assert!(
        store
            .set_sync_schedule_enabled(connection.id, false)
            .await
            .expect("disable")
    );
    assert!(
        store
            .due_sync_schedule(at_micros(200))
            .await
            .expect("disabled")
            .is_none(),
        "a disabled schedule never runs"
    );
    assert!(
        !store
            .advance_sync_schedule(ConnectionId::from_u128(995), at_micros(1))
            .await
            .expect("unknown")
    );
}

/// Reading a connection's schedule, latest job and source choice, and
/// deleting it (owner only).
/// The re-login secret of ADR-0005 and the per-job write-ahead marker.
async fn unattended_relogin(store: Arc<dyn Store>) {
    let (home, alice, bob) = household(&*store).await;
    let connection = store
        .create_connection(connection(home, alice))
        .await
        .expect("connection");
    let unknown = ConnectionId::from_u128(996);
    let relogin = |id| {
        let store = Arc::clone(&store);
        async move {
            store
                .connection_secrets(id)
                .await
                .expect("secrets")
                .expect("exists")
                .sealed_relogin
        }
    };

    // Off by default; stored, then erased.
    assert_eq!(relogin(connection.id).await, None);
    assert!(
        store
            .set_connection_relogin(connection.id, Some("sealed-relogin-1".to_owned()))
            .await
            .expect("set")
    );
    assert_eq!(
        relogin(connection.id).await.as_deref(),
        Some("sealed-relogin-1")
    );
    let secrets = store
        .connection_secrets(connection.id)
        .await
        .expect("secrets")
        .expect("exists");
    assert_eq!(secrets.sealed_credentials, "sealed-fake-credentials");
    assert!(
        store
            .set_connection_relogin(connection.id, None)
            .await
            .expect("erase")
    );
    assert_eq!(relogin(connection.id).await, None);
    assert!(
        !store
            .set_connection_relogin(unknown, Some("x".to_owned()))
            .await
            .expect("unknown")
    );

    // Replacing the credential erases it in the same write.
    store
        .set_connection_relogin(connection.id, Some("sealed-relogin-2".to_owned()))
        .await
        .expect("set");
    assert!(
        store
            .set_connection_credentials(connection.id, "sealed-new-credentials".to_owned())
            .await
            .expect("credentials")
    );
    assert_eq!(relogin(connection.id).await, None);

    // Choosing Enable Banking erases it; choosing direct keeps it.
    store
        .set_connection_relogin(connection.id, Some("sealed-relogin-3".to_owned()))
        .await
        .expect("set");
    assert!(
        store
            .set_connection_source(connection.id, SyncSourceKind::Direct)
            .await
            .expect("direct")
    );
    assert_eq!(
        relogin(connection.id).await.as_deref(),
        Some("sealed-relogin-3")
    );
    assert!(
        store
            .set_connection_source(connection.id, SyncSourceKind::EnableBanking)
            .await
            .expect("enable banking")
    );
    assert_eq!(relogin(connection.id).await, None);
    store
        .set_connection_source(connection.id, SyncSourceKind::Direct)
        .await
        .expect("back to direct");
    assert_eq!(relogin(connection.id).await, None, "a new opt-in is needed");

    // Another connection is untouched by all of this.
    let other = store
        .create_connection(self::connection(home, bob))
        .await
        .expect("other");
    store
        .set_connection_relogin(other.id, Some("sealed-relogin-bob".to_owned()))
        .await
        .expect("set");
    store
        .set_connection_credentials(connection.id, "sealed-again".to_owned())
        .await
        .expect("credentials");
    assert_eq!(
        relogin(other.id).await.as_deref(),
        Some("sealed-relogin-bob")
    );
    // Deleting the connection drops it with the row.
    assert!(
        store
            .delete_connection(bob, other.id)
            .await
            .expect("delete")
    );
    assert!(
        store
            .connection_secrets(other.id)
            .await
            .expect("secrets")
            .is_none()
    );

    // The job marker: none on a new job.
    let created = store
        .ensure_sync_job(job(home, connection.id))
        .await
        .expect("job");
    assert_eq!(created.relogin, None);
    let lease = store
        .claim_due_sync_job("worker-1", at_micros(0), at_micros(30))
        .await
        .expect("claim")
        .expect("due");
    assert_eq!(lease.job.relogin, None);

    // `Accepted` needs `Sent` first.
    assert!(
        !store
            .mark_sync_job_relogin(&lease, ReloginMarker::Accepted)
            .await
            .expect("accepted first")
    );
    // A stale token writes nothing.
    let stale = SyncJobLease {
        token: lease.token + 1,
        ..lease.clone()
    };
    assert!(
        !store
            .mark_sync_job_relogin(&stale, ReloginMarker::Sent)
            .await
            .expect("stale")
    );
    assert!(
        store
            .mark_sync_job_relogin(&lease, ReloginMarker::Sent)
            .await
            .expect("sent")
    );
    // Never twice.
    assert!(
        !store
            .mark_sync_job_relogin(&lease, ReloginMarker::Sent)
            .await
            .expect("sent twice")
    );
    assert_eq!(
        store
            .get_sync_job(created.id)
            .await
            .expect("get")
            .expect("exists")
            .relogin,
        Some(ReloginMarker::Sent)
    );

    // A retry keeps the marker, and a reclaim sees it.
    assert!(
        store
            .finish_sync_job(
                &lease,
                SyncJobOutcome::Retry { at: at_micros(40) },
                at_micros(10)
            )
            .await
            .expect("retry")
    );
    let again = store
        .claim_due_sync_job("worker-2", at_micros(50), at_micros(80))
        .await
        .expect("claim")
        .expect("due");
    assert_eq!(again.job.relogin, Some(ReloginMarker::Sent));
    // The old lease can no longer write, the new one can.
    assert!(
        !store
            .mark_sync_job_relogin(&lease, ReloginMarker::Accepted)
            .await
            .expect("old lease")
    );
    assert!(
        store
            .mark_sync_job_relogin(&again, ReloginMarker::Accepted)
            .await
            .expect("accepted")
    );
    assert!(
        !store
            .mark_sync_job_relogin(&again, ReloginMarker::Sent)
            .await
            .expect("no way back")
    );
    assert_eq!(
        store
            .active_sync_job(connection.id)
            .await
            .expect("active")
            .expect("exists")
            .relogin,
        Some(ReloginMarker::Accepted)
    );
    // A finished job no longer takes markers.
    assert!(
        store
            .finish_sync_job(&again, SyncJobOutcome::Succeeded, at_micros(60))
            .await
            .expect("finish")
    );
    assert_eq!(
        store
            .latest_sync_job(connection.id)
            .await
            .expect("latest")
            .expect("exists")
            .relogin,
        Some(ReloginMarker::Accepted)
    );
    // The next job starts without one.
    let next = store
        .ensure_sync_job(job(home, connection.id))
        .await
        .expect("next job");
    assert_ne!(next.id, created.id);
    assert_eq!(next.relogin, None);
}

async fn connection_lifecycle(store: Arc<dyn Store>) {
    let (home, alice, bob) = household(&*store).await;
    let connection = store
        .create_connection(connection(home, alice))
        .await
        .expect("connection");
    let unknown = ConnectionId::from_u128(997);

    // Schedule: none, then the one set.
    assert_eq!(
        store.get_sync_schedule(connection.id).await.expect("none"),
        None
    );
    let schedule = SyncSchedule {
        connection_id: connection.id,
        interval_seconds: 21_600,
        next_run_at: at_micros(100),
        enabled: true,
    };
    store.set_sync_schedule(schedule).await.expect("set");
    assert_eq!(
        store.get_sync_schedule(connection.id).await.expect("read"),
        Some(schedule)
    );

    // Latest job: none, then the newest whatever its status.
    assert_eq!(
        store.latest_sync_job(connection.id).await.expect("none"),
        None
    );
    let first = store
        .ensure_sync_job(job(home, connection.id))
        .await
        .expect("job");
    let lease = store
        .claim_due_sync_job("w", at_micros(0), at_micros(30))
        .await
        .expect("claim")
        .expect("due");
    assert!(
        store
            .finish_sync_job(&lease, SyncJobOutcome::Succeeded, at_micros(1))
            .await
            .expect("finish")
    );
    let latest = store
        .latest_sync_job(connection.id)
        .await
        .expect("latest")
        .expect("one");
    assert_eq!(latest.id, first.id);
    assert_eq!(latest.status, SyncJobStatus::Succeeded);
    let second = store
        .ensure_sync_job(job(home, connection.id))
        .await
        .expect("second");
    assert_eq!(
        store
            .latest_sync_job(connection.id)
            .await
            .expect("latest")
            .map(|job| job.id),
        Some(second.id)
    );

    // Source choice: direct and healthy by default.
    assert_eq!(
        store
            .connection_source_state(connection.id)
            .await
            .expect("state"),
        Some(ConnectionSourceState::default())
    );
    assert_eq!(
        store.connection_source_state(unknown).await.expect("none"),
        None
    );
    assert!(
        !store
            .dismiss_source_proposal(connection.id)
            .await
            .expect("nothing to dismiss"),
        "no proposal while the direct connector works"
    );
    assert!(
        store
            .set_direct_broken_since(connection.id, Some(at_micros(5)))
            .await
            .expect("broken")
    );
    assert!(
        store
            .dismiss_source_proposal(connection.id)
            .await
            .expect("dismiss")
    );
    assert_eq!(
        store
            .connection_source_state(connection.id)
            .await
            .expect("state"),
        Some(ConnectionSourceState {
            source: SyncSourceKind::Direct,
            direct_broken_since: Some(at_micros(5)),
            proposal_dismissed: true,
        })
    );
    assert!(
        store
            .set_connection_source(connection.id, SyncSourceKind::EnableBanking)
            .await
            .expect("switch")
    );
    // A new episode clears the dismissal; the choice is kept.
    assert!(
        store
            .set_direct_broken_since(connection.id, None)
            .await
            .expect("recovered")
    );
    assert_eq!(
        store
            .connection_source_state(connection.id)
            .await
            .expect("state"),
        Some(ConnectionSourceState {
            source: SyncSourceKind::EnableBanking,
            direct_broken_since: None,
            proposal_dismissed: false,
        })
    );
    assert!(
        !store
            .set_connection_source(unknown, SyncSourceKind::Direct)
            .await
            .expect("unknown")
    );
    assert!(
        !store
            .set_direct_broken_since(unknown, None)
            .await
            .expect("unknown")
    );

    // Deleting: only the owner, and it takes its jobs and schedule along.
    assert!(
        !store
            .delete_connection(bob, connection.id)
            .await
            .expect("not bob's")
    );
    assert!(
        store
            .get_connection(connection.id)
            .await
            .expect("read")
            .is_some()
    );
    assert!(
        store
            .delete_connection(alice, connection.id)
            .await
            .expect("delete")
    );
    assert!(
        !store
            .delete_connection(alice, connection.id)
            .await
            .expect("already gone")
    );
    assert!(
        store
            .get_connection(connection.id)
            .await
            .expect("read")
            .is_none()
    );
    assert_eq!(
        store.get_sync_job(second.id).await.expect("job"),
        None,
        "jobs go with their connection"
    );
    assert_eq!(
        store.get_sync_schedule(connection.id).await.expect("read"),
        None
    );
}

async fn ingestion(store: Arc<dyn Store>) {
    let (home, alice, _) = household(&*store).await;
    let connection = store
        .create_connection(connection(home, alice))
        .await
        .expect("connection");
    let account = store
        .create_account(checking(home, "Alice checking", None), alice)
        .await
        .expect("account");
    let now = at_micros(0);
    let day = |d: u8| date(2026, 1, d);
    let salary = incoming(
        Some(("bk-1", 0)),
        day(10),
        250_000,
        TransactionStatus::Booked,
    );

    // A booked row is stored once, however many times it arrives.
    store
        .ingest_transactions(
            connection.id,
            account.id,
            vec![salary.clone()],
            day(1),
            day(31),
            now,
        )
        .await
        .expect("first");
    store
        .ingest_transactions(
            connection.id,
            account.id,
            vec![salary.clone()],
            day(1),
            day(31),
            now,
        )
        .await
        .expect("again");
    let listed = store.list_transactions(account.id, 10).await.expect("list");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].remote_id.as_deref(), Some("bk-1"));
    assert_eq!(listed[0].occurrence_index, Some(0));

    // Twins: the same content under two occurrence indexes.
    for index in [0, 1] {
        store
            .ingest_transactions(
                connection.id,
                account.id,
                vec![incoming(
                    Some(("bk-twin", index)),
                    day(11),
                    -350,
                    TransactionStatus::Booked,
                )],
                day(1),
                day(31),
                now,
            )
            .await
            .expect("twin");
    }
    let twins = store
        .list_transactions(account.id, 10)
        .await
        .expect("list")
        .into_iter()
        .filter(|t| t.remote_id.as_deref() == Some("bk-twin"))
        .count();
    assert_eq!(twins, 2, "both twins are kept");

    // Pending -> booked on the same key updates one row.
    store
        .ingest_transactions(
            connection.id,
            account.id,
            vec![incoming(
                Some(("bk-2", 0)),
                day(12),
                -1_000,
                TransactionStatus::Pending,
            )],
            day(1),
            day(31),
            now,
        )
        .await
        .expect("pending");
    store
        .ingest_transactions(
            connection.id,
            account.id,
            vec![incoming(
                Some(("bk-2", 0)),
                day(12),
                -1_000,
                TransactionStatus::Booked,
            )],
            day(1),
            day(31),
            now,
        )
        .await
        .expect("booked");
    let booked = store
        .list_transactions(account.id, 10)
        .await
        .expect("list")
        .into_iter()
        .find(|t| t.remote_id.as_deref() == Some("bk-2"))
        .expect("exists");
    assert_eq!(booked.status, TransactionStatus::Booked);

    // The bank books it under a new id: the local row keeps its id.
    store
        .ingest_transactions(
            connection.id,
            account.id,
            vec![incoming(
                Some(("bk-3", 0)),
                day(13),
                -500,
                TransactionStatus::Pending,
            )],
            day(1),
            day(31),
            now,
        )
        .await
        .expect("pending");
    let pending = store
        .list_transactions(account.id, 10)
        .await
        .expect("list")
        .into_iter()
        .find(|t| t.remote_id.as_deref() == Some("bk-3"))
        .expect("exists");
    store
        .ingest_transactions(
            connection.id,
            account.id,
            vec![incoming(
                Some(("bk-3-booked", 0)),
                day(13),
                -500,
                TransactionStatus::Booked,
            )],
            day(1),
            day(31),
            now,
        )
        .await
        .expect("booked under a new id");
    let paired = store
        .get_transaction(pending.id)
        .await
        .expect("get")
        .expect("still there");
    assert_eq!(paired.remote_id.as_deref(), Some("bk-3-booked"));
    assert_eq!(paired.status, TransactionStatus::Booked);
    assert_eq!(
        store
            .list_transactions(account.id, 10)
            .await
            .expect("list")
            .into_iter()
            .filter(|t| t.booking_date == day(13))
            .count(),
        1,
        "the paired row is not double-counted"
    );

    // A manual pending transaction on the same account is never part of the
    // sync's replaceable set: it has no source connection.
    let manual_pending = store
        .create_transaction(
            alice,
            NewTransaction {
                status: TransactionStatus::Pending,
                ..manual(account.id, day(14), -1_234, "Fake manual pending")
            },
        )
        .await
        .expect("manual pending");

    // Id-less pending rows are one replaceable set.
    store
        .ingest_transactions(
            connection.id,
            account.id,
            vec![
                incoming(None, day(14), -300, TransactionStatus::Pending),
                incoming(None, day(14), -300, TransactionStatus::Pending),
            ],
            day(1),
            day(31),
            now,
        )
        .await
        .expect("ghosts");
    let ghosts = store
        .list_transactions(account.id, 20)
        .await
        .expect("list")
        .into_iter()
        .filter(|t| t.remote_id.is_none())
        .count();
    assert_eq!(ghosts, 3, "two synced ghosts and the manual pending row");
    store
        .ingest_transactions(connection.id, account.id, Vec::new(), day(1), day(31), now)
        .await
        .expect("replace");
    let unlabelled = store
        .list_transactions(account.id, 20)
        .await
        .expect("list")
        .into_iter()
        .filter(|t| t.remote_id.is_none())
        .collect::<Vec<_>>();
    assert_eq!(
        unlabelled.iter().map(|t| t.id).collect::<Vec<_>>(),
        vec![manual_pending.id],
        "the sync's set is gone, the manual row stays"
    );

    // An identified pending row disappears once a complete fetch stops
    // returning it, but only for booking days the fetch covers.
    store
        .ingest_transactions(
            connection.id,
            account.id,
            vec![incoming(
                Some(("bk-day20", 0)),
                day(20),
                -700,
                TransactionStatus::Pending,
            )],
            day(1),
            day(31),
            now,
        )
        .await
        .expect("pending");
    store
        .ingest_transactions(connection.id, account.id, Vec::new(), day(1), day(19), now)
        .await
        .expect("partial fetch");
    assert!(
        store
            .list_transactions(account.id, 20)
            .await
            .expect("list")
            .iter()
            .any(|t| t.remote_id.as_deref() == Some("bk-day20")),
        "an uncovered day keeps its pending row"
    );
    store
        .ingest_transactions(connection.id, account.id, Vec::new(), day(1), day(31), now)
        .await
        .expect("complete fetch");
    assert!(
        !store
            .list_transactions(account.id, 20)
            .await
            .expect("list")
            .iter()
            .any(|t| t.remote_id.as_deref() == Some("bk-day20")),
        "the cancelled pending row is gone"
    );

    // Inconsistent input is refused, and nothing is written.
    let before = store
        .list_transactions(account.id, 50)
        .await
        .expect("list")
        .len();
    let invalid = [
        incoming(None, day(1), 1, TransactionStatus::Booked),
        IncomingTransaction {
            occurrence_index: None,
            ..incoming(Some(("bk-x", 0)), day(1), 1, TransactionStatus::Booked)
        },
        IncomingTransaction {
            remote_id: None,
            ..incoming(Some(("bk-x", 0)), day(1), 1, TransactionStatus::Pending)
        },
    ];
    for bad in invalid {
        let result = store
            .ingest_transactions(connection.id, account.id, vec![bad], day(1), day(31), now)
            .await;
        assert!(
            matches!(result, Err(StoreError::InvalidIngestion(_))),
            "{result:?}"
        );
    }
    let twin = incoming(Some(("bk-dup", 0)), day(1), 1, TransactionStatus::Booked);
    let duplicate = store
        .ingest_transactions(
            connection.id,
            account.id,
            vec![twin.clone(), twin],
            day(1),
            day(31),
            now,
        )
        .await;
    assert!(
        matches!(duplicate, Err(StoreError::InvalidIngestion(_))),
        "{duplicate:?}"
    );
    assert_eq!(
        store
            .list_transactions(account.id, 50)
            .await
            .expect("list")
            .len(),
        before,
        "refused batches wrote nothing"
    );
}

async fn concurrent_bootstrap(store: Arc<dyn Store>) {
    let mut tasks = Vec::new();
    for n in 0..8 {
        let store = Arc::clone(&store);
        tasks.push(tokio::spawn(async move {
            store
                .bootstrap(
                    "Race home",
                    member("Racer", &format!("racer{n}@example.test")),
                )
                .await
        }));
    }
    let mut created = 0;
    for task in tasks {
        match task.await.expect("task") {
            Ok(_) => created += 1,
            Err(StoreError::Conflict) => {}
            Err(other) => panic!("unexpected error: {other:?}"),
        }
    }
    assert_eq!(created, 1, "exactly one household");
}

async fn last_owner(store: Arc<dyn Store>) {
    let (home, alice, bob) = household(&*store).await;
    let account = store
        .create_account(checking(home, "Alice only", None), alice)
        .await
        .expect("account");
    let demote = AccountAccess {
        account_id: account.id,
        user_id: alice,
        permission: Permission::Write,
    };
    let result = store.set_account_access(alice, demote).await;
    assert!(
        matches!(result, Err(StoreError::LastOwner)),
        "demoting the last owner must be refused"
    );
    let result = store.revoke_account_access(alice, account.id, alice).await;
    assert!(
        matches!(result, Err(StoreError::LastOwner)),
        "revoking the last owner must be refused"
    );
    let grants = store.list_account_access(account.id).await.expect("grants");
    assert_eq!(
        permission_on(&grants, alice, account.id),
        Some(Permission::Owner),
        "refused changes wrote nothing"
    );

    // With a second owner, either one may step down.
    store
        .set_account_access(
            alice,
            AccountAccess {
                account_id: account.id,
                user_id: bob,
                permission: Permission::Owner,
            },
        )
        .await
        .expect("second owner");
    store
        .set_account_access(alice, demote)
        .await
        .expect("demote alice");
    assert!(
        store
            .revoke_account_access(bob, account.id, alice)
            .await
            .expect("revoke alice")
    );
    let result = store.revoke_account_access(bob, account.id, bob).await;
    assert!(
        matches!(result, Err(StoreError::LastOwner)),
        "revoking the last owner must be refused"
    );
}

/// Two owners step down at the same time: one must win, and the account
/// keeps exactly one owner.
async fn concurrent_last_owner(store: Arc<dyn Store>) {
    let (home, alice, bob) = household(&*store).await;
    for round in 0..8 {
        let account = store
            .create_account(checking(home, &format!("Joint {round}"), None), alice)
            .await
            .expect("account");
        store
            .set_account_access(
                alice,
                AccountAccess {
                    account_id: account.id,
                    user_id: bob,
                    permission: Permission::Owner,
                },
            )
            .await
            .expect("second owner");
        let mut tasks = Vec::new();
        for user in [alice, bob] {
            let store = Arc::clone(&store);
            tasks.push(tokio::spawn(async move {
                store.revoke_account_access(user, account.id, user).await
            }));
        }
        let mut revoked = 0;
        for task in tasks {
            match task.await.expect("task") {
                Ok(true) => revoked += 1,
                Err(StoreError::LastOwner) => {}
                other => panic!("unexpected result: {other:?}"),
            }
        }
        assert_eq!(revoked, 1, "exactly one revoke wins");
        let grants = store.list_account_access(account.id).await.expect("grants");
        let owners = grants
            .iter()
            .filter(|grant| grant.permission == Permission::Owner)
            .count();
        assert_eq!(owners, 1, "the account keeps an owner");
    }
}

/// A duplicate IBAN counts only on accounts the owner holds a grant on,
/// whatever its permission, and stops counting once the grant is gone.
async fn duplicate_iban_follows_visibility(store: Arc<dyn Store>) {
    let (home, alice, bob) = household(&*store).await;
    let iban = "FR7600000000000000000000097";
    let joint = store
        .create_account(checking(home, "Alice joint", Some(iban)), alice)
        .await
        .expect("alice");
    store
        .set_account_access(
            alice,
            AccountAccess {
                account_id: joint.id,
                user_id: bob,
                permission: Permission::Read,
            },
        )
        .await
        .expect("share");
    let refused = store
        .create_account(checking(home, "Bob copy", Some(iban)), bob)
        .await;
    assert!(
        matches!(refused, Err(StoreError::DuplicateIban)),
        "a shared account counts as seen"
    );
    store
        .revoke_account_access(alice, joint.id, bob)
        .await
        .expect("revoke");
    store
        .create_account(checking(home, "Bob copy", Some(iban)), bob)
        .await
        .expect("no longer visible: accepted");
}

/// How many times each race below is replayed: enough to hit the window
/// between a check and its write without the lock, still fast.
const RACE_ROUNDS: usize = 16;

/// Alice creates the same IBAN twice at once: exactly one creation wins.
async fn concurrent_duplicate_iban(store: Arc<dyn Store>) {
    let (home, alice, _) = household(&*store).await;
    for round in 0..RACE_ROUNDS {
        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        let mut tasks = Vec::new();
        for name in ["First", "Second"] {
            let (store, barrier) = (Arc::clone(&store), Arc::clone(&barrier));
            tasks.push(tokio::spawn(async move {
                barrier.wait().await;
                store
                    .create_account(
                        checking(home, name, Some("FR76 0000 0000 0000 0000 0000 097")),
                        alice,
                    )
                    .await
            }));
        }
        let mut created = Vec::new();
        for task in tasks {
            match task.await.expect("task") {
                Ok(account) => created.push(account.id),
                Err(StoreError::DuplicateIban) => {}
                Err(other) => panic!("round {round}: unexpected error {:?}", other.class()),
            }
        }
        assert_eq!(created.len(), 1, "round {round}: exactly one account");
        for id in created {
            assert!(store.delete_account(alice, id).await.expect("clean up"));
        }
    }
}

/// Alice revokes Bob while Bob, a co-owner until then, re-grants himself:
/// Bob's permission is checked inside the write transaction, so once the
/// revocation commits his grant cannot come back.
async fn concurrent_share_and_revoke(store: Arc<dyn Store>) {
    let (home, alice, bob) = household(&*store).await;
    for round in 0..RACE_ROUNDS {
        let account = store
            .create_account(checking(home, &format!("Joint {round}"), None), alice)
            .await
            .expect("account");
        let bob_owner = AccountAccess {
            account_id: account.id,
            user_id: bob,
            permission: Permission::Owner,
        };
        store
            .set_account_access(alice, bob_owner)
            .await
            .expect("second owner");
        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        let revoke = {
            let (store, barrier) = (Arc::clone(&store), Arc::clone(&barrier));
            tokio::spawn(async move {
                barrier.wait().await;
                store.revoke_account_access(alice, account.id, bob).await
            })
        };
        let regrant = {
            let (store, barrier) = (Arc::clone(&store), Arc::clone(&barrier));
            tokio::spawn(async move {
                barrier.wait().await;
                store.set_account_access(bob, bob_owner).await
            })
        };
        assert!(
            matches!(revoke.await.expect("task"), Ok(true)),
            "round {round}: the revocation goes through"
        );
        match regrant.await.expect("task") {
            Ok(()) | Err(StoreError::NotFound) => {}
            Err(other) => panic!("round {round}: unexpected error {:?}", other.class()),
        }
        let grants = store.list_account_access(account.id).await.expect("grants");
        assert_eq!(
            permission_on(&grants, bob, account.id),
            None,
            "round {round}: a revoked member got their access back"
        );
    }
}

/// Alice revokes Bob while Bob, a co-owner until then, deletes the account:
/// one of them wins, and a revoked Bob never deletes it.
async fn concurrent_delete_and_revoke(store: Arc<dyn Store>) {
    let (home, alice, bob) = household(&*store).await;
    for round in 0..RACE_ROUNDS {
        let account = store
            .create_account(checking(home, &format!("Joint {round}"), None), alice)
            .await
            .expect("account");
        store
            .set_account_access(
                alice,
                AccountAccess {
                    account_id: account.id,
                    user_id: bob,
                    permission: Permission::Owner,
                },
            )
            .await
            .expect("second owner");
        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        let revoke = {
            let (store, barrier) = (Arc::clone(&store), Arc::clone(&barrier));
            tokio::spawn(async move {
                barrier.wait().await;
                store.revoke_account_access(alice, account.id, bob).await
            })
        };
        let delete = {
            let (store, barrier) = (Arc::clone(&store), Arc::clone(&barrier));
            tokio::spawn(async move {
                barrier.wait().await;
                store.delete_account(bob, account.id).await
            })
        };
        let revoked = revoke.await.expect("task");
        let deleted = delete.await.expect("task");
        let exists = store.get_account(account.id).await.expect("get").is_some();
        match (revoked, deleted) {
            // Bob deleted first; Alice's grant went with the account.
            (Err(StoreError::NotFound), Ok(true)) => assert!(!exists, "round {round}"),
            // Alice revoked first; Bob's delete is refused.
            (Ok(true), Err(StoreError::NotFound)) => assert!(exists, "round {round}"),
            (revoked, deleted) => panic!(
                "round {round}: unexpected outcome (revoke ok: {}, delete ok: {})",
                revoked.is_ok(),
                deleted.is_ok()
            ),
        }
    }
}

/// Bob, a writer, keeps adding transactions while Alice revokes him and
/// then counts them: no transaction may appear after the revocation she
/// observed.
async fn concurrent_transaction_and_revoke(store: Arc<dyn Store>) {
    let (home, alice, bob) = household(&*store).await;
    for round in 0..RACE_ROUNDS {
        let account = store
            .create_account(checking(home, &format!("Joint {round}"), None), alice)
            .await
            .expect("account");
        store
            .set_account_access(
                alice,
                AccountAccess {
                    account_id: account.id,
                    user_id: bob,
                    permission: Permission::Write,
                },
            )
            .await
            .expect("writer");
        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        let writes = {
            let (store, barrier) = (Arc::clone(&store), Arc::clone(&barrier));
            tokio::spawn(async move {
                barrier.wait().await;
                let mut added = 0usize;
                for _ in 0..200 {
                    let entry = manual(account.id, date(2026, 1, 1), -100, "Fake shop");
                    match store.create_transaction(bob, entry).await {
                        Ok(_) => added += 1,
                        Err(StoreError::NotFound) => return added,
                        Err(other) => panic!("unexpected error {:?}", other.class()),
                    }
                }
                panic!("the revocation never took effect");
            })
        };
        let seen = {
            let (store, barrier) = (Arc::clone(&store), Arc::clone(&barrier));
            tokio::spawn(async move {
                barrier.wait().await;
                tokio::task::yield_now().await;
                assert!(
                    store
                        .revoke_account_access(alice, account.id, bob)
                        .await
                        .expect("revoke")
                );
                store
                    .list_transactions(account.id, 1000)
                    .await
                    .expect("list")
                    .len()
            })
        };
        let added = writes.await.expect("task");
        let seen = seen.await.expect("task");
        let total = store
            .list_transactions(account.id, 1000)
            .await
            .expect("list")
            .len();
        assert_eq!(total, added, "round {round}: every success was stored");
        assert_eq!(
            total, seen,
            "round {round}: a transaction landed after the revocation"
        );
    }
}

// --- Backend-specific checks -------------------------------------------

trait TruncMicros {
    fn trunc_micros(self) -> Self;
}

impl TruncMicros for Timestamp {
    fn trunc_micros(self) -> Self {
        use chrono::SubsecRound;
        self.trunc_subsecs(6)
    }
}

#[tokio::test]
async fn sqlite_file_uses_wal_and_survives_reopen() {
    let dir = temp_dir();
    let path = dir.join("solde.db");
    let url = format!("sqlite://{}", path.display());
    let store = solde_storage::connect(&url).await.expect("open");
    let (home, _) = store
        .bootstrap("Test home", member("Alice Test", "alice@example.test"))
        .await
        .expect("bootstrap");
    drop(store);

    let raw = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(SqliteConnectOptions::new().filename(&path))
        .await
        .expect("raw open");
    let mode: String = sqlx::query_scalar("PRAGMA journal_mode")
        .fetch_one(&raw)
        .await
        .expect("pragma");
    assert_eq!(mode, "wal");
    raw.close().await;

    // Reopening migrates nothing and keeps the data.
    let store = solde_storage::connect(&url).await.expect("reopen");
    assert_eq!(
        store.schema_version().await.expect("version"),
        SCHEMA_VERSION
    );
    assert!(store.get_household(home.id).await.expect("get").is_some());
    let _ = std::fs::remove_dir_all(dir);
}

/// Two stores on one file (two processes, say) bootstrapping at once: one
/// wins, the other gets `Conflict`, not a database error from acting on a
/// stale snapshot.
#[tokio::test]
async fn sqlite_file_shared_by_two_stores_bootstraps_once() {
    let dir = temp_dir();
    let path = dir.join("solde.db");
    SqlStore::open_sqlite_file(&path)
        .await
        .expect("create")
        .close()
        .await;
    let first = SqlStore::open_sqlite_file(&path).await.expect("first open");
    let second = SqlStore::open_sqlite_file(&path)
        .await
        .expect("second open");
    let (a, b) = tokio::join!(
        first.bootstrap("Test home", member("Alice Test", "alice@example.test")),
        second.bootstrap("Other home", member("Eve Test", "eve@example.test"))
    );
    let conflicts = [&a, &b]
        .iter()
        .filter(|r| matches!(r, Err(StoreError::Conflict)))
        .count();
    assert!(
        a.is_ok() != b.is_ok() && conflicts == 1,
        "exactly one bootstrap must win and the other must conflict"
    );
    first.close().await;
    second.close().await;
    let _ = std::fs::remove_dir_all(dir);
}

/// Two stores on one file creating the same IBAN for the same owner at
/// once: one wins, the other gets `DuplicateIban`, not a database error
/// from acting on a stale snapshot.
#[tokio::test]
async fn sqlite_file_shared_by_two_stores_refuses_duplicate_iban() {
    let dir = temp_dir();
    let path = dir.join("solde.db");
    let first = SqlStore::open_sqlite_file(&path).await.expect("first open");
    let (home, alice) = first
        .bootstrap("Test home", member("Alice Test", "alice@example.test"))
        .await
        .expect("bootstrap");
    let second = SqlStore::open_sqlite_file(&path)
        .await
        .expect("second open");
    for round in 0..RACE_ROUNDS {
        let iban = Some("FR7600000000000000000000097");
        let (a, b) = tokio::join!(
            first.create_account(checking(home.id, "First", iban), alice.id),
            second.create_account(checking(home.id, "Second", iban), alice.id)
        );
        let duplicates = [&a, &b]
            .iter()
            .filter(|r| matches!(r, Err(StoreError::DuplicateIban)))
            .count();
        assert!(
            a.is_ok() != b.is_ok() && duplicates == 1,
            "round {round}: exactly one creation must win and the other must be a duplicate"
        );
        let created = a.or(b).expect("one account");
        assert!(
            first
                .delete_account(alice.id, created.id)
                .await
                .expect("clean up")
        );
    }
    first.close().await;
    second.close().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn sqlite_file_refuses_newer_schema() {
    let dir = temp_dir();
    let path = dir.join("solde.db");
    let store = SqlStore::open_sqlite_file(&path).await.expect("open");
    store.close().await;

    let raw = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(SqliteConnectOptions::new().filename(&path))
        .await
        .expect("raw open");
    sqlx::query(
        "INSERT INTO schema_meta (version, name, applied_at) \
         VALUES (999, 'from-the-future', '2100-01-01T00:00:00.000000Z')",
    )
    .execute(&raw)
    .await
    .expect("bump version");
    raw.close().await;

    let refused = SqlStore::open_sqlite_file(&path).await;
    assert!(
        matches!(
            refused,
            Err(StoreError::SchemaTooNew { database: 999, binary }) if binary == SCHEMA_VERSION
        ),
        "{:?}",
        refused.err()
    );
    let _ = std::fs::remove_dir_all(dir);
}

/// An upgrade to schema 10 pairs the transactions already stored.
#[tokio::test]
async fn sqlite_file_upgrade_pairs_existing_transfers() {
    let dir = temp_dir();
    let path = dir.join("solde.db");
    let store = SqlStore::open_sqlite_file(&path).await.expect("open");
    let (home, alice, _) = household(&store).await;
    let from = store
        .create_account(checking(home, "Alice checking", None), alice)
        .await
        .expect("from");
    let to = store
        .create_account(checking(home, "Alice savings", None), alice)
        .await
        .expect("to");
    let day = |d: u8| date(2026, 5, d);
    store
        .create_transaction(alice, manual(from.id, day(1), -2_000, "Fake out"))
        .await
        .expect("out");
    store
        .create_transaction(alice, manual(to.id, day(2), 2_000, "Fake in"))
        .await
        .expect("in");
    assert_eq!(
        store
            .list_account_transfers(to.id)
            .await
            .expect("paired")
            .len(),
        1
    );
    store.close().await;

    // Roll the database back to schema 9, as an older Solde left it.
    let raw = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(SqliteConnectOptions::new().filename(&path))
        .await
        .expect("raw open");
    sqlx::raw_sql(
        "DROP TABLE transfer_links; DROP TABLE budgets; \
         DROP TABLE positions; DROP TABLE quotes; DROP TABLE account_identities; \
         DROP INDEX transactions_booking_idx; \
         DROP INDEX transactions_category_booking_idx; \
         ALTER TABLE bank_connections DROP COLUMN sealed_relogin; \
         ALTER TABLE sync_jobs DROP COLUMN relogin_marker; \
         DELETE FROM schema_meta WHERE version >= 10;",
    )
    .execute(&raw)
    .await
    .expect("roll back");
    raw.close().await;

    let store = SqlStore::open_sqlite_file(&path).await.expect("upgrade");
    assert_eq!(
        store.schema_version().await.expect("version"),
        SCHEMA_VERSION
    );
    assert_eq!(
        store
            .list_account_transfers(from.id)
            .await
            .expect("backfilled")
            .len(),
        1
    );
    store.close().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn postgres_refuses_newer_schema_and_reopens() {
    let Some((options, schema)) = pg_schema().await else {
        return;
    };
    let store = SqlStore::connect_postgres(options.clone())
        .await
        .expect("connect");
    store.close().await;
    // Reopening an up-to-date schema is a no-op.
    let store = SqlStore::connect_postgres(options.clone())
        .await
        .expect("reconnect");
    assert_eq!(
        store.schema_version().await.expect("version"),
        SCHEMA_VERSION
    );
    store.close().await;

    let raw = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(options.clone())
        .await
        .expect("raw connect");
    sqlx::query(
        "INSERT INTO schema_meta (version, name, applied_at) \
         VALUES (999, 'from-the-future', now())",
    )
    .execute(&raw)
    .await
    .expect("bump version");
    raw.close().await;

    let refused = SqlStore::connect_postgres(options.clone()).await;
    assert!(
        matches!(refused, Err(StoreError::SchemaTooNew { database: 999, .. })),
        "{:?}",
        refused.err()
    );
    drop_pg_schema(&options, &schema).await;
}

#[tokio::test]
async fn connect_dispatches_on_url() {
    let store = solde_storage::connect("sqlite::memory:")
        .await
        .expect("memory");
    assert_eq!(store.backend(), Backend::Sqlite);
    assert!(matches!(
        solde_storage::connect("mysql://localhost/solde").await,
        Err(StoreError::UnsupportedUrl)
    ));
    assert!(matches!(
        solde_storage::connect("not a url").await,
        Err(StoreError::UnsupportedUrl)
    ));
}

async fn positions_and_quotes(store: Arc<dyn Store>) {
    let (home, alice, _bob) = household(&*store).await;
    let account = store
        .create_account(checking(home, "Alice investments", None), alice)
        .await
        .expect("account");

    assert!(
        store
            .list_positions(account.id)
            .await
            .expect("list")
            .is_empty()
    );
    assert!(
        store
            .list_quotes(account.id)
            .await
            .expect("list")
            .is_empty()
    );

    let first = at_micros(0);
    store
        .replace_positions(
            account.id,
            vec![
                IncomingPosition {
                    isin: Some("XX0000000001".to_owned()),
                    name: "EXAMPLE WORLD INDEX FUND".to_owned(),
                    quantity: "12.5".to_owned(),
                    unit_price: Some("98.4".to_owned()),
                    unit_cost: Some("80.1234".to_owned()),
                    market_value_minor: Some(123_000),
                    currency: Currency::EUR,
                },
                IncomingPosition {
                    isin: None,
                    name: "UNLISTED NOTE".to_owned(),
                    quantity: "1".to_owned(),
                    unit_price: None,
                    unit_cost: None,
                    market_value_minor: None,
                    currency: Currency::EUR,
                },
            ],
            first,
        )
        .await
        .expect("positions");

    let stored = store.list_positions(account.id).await.expect("list");
    assert_eq!(stored.len(), 2);
    assert_eq!(stored[0].isin.as_deref(), Some("XX0000000001"));
    assert_eq!(stored[0].quantity, "12.5");
    assert_eq!(stored[0].unit_price.as_deref(), Some("98.4"));
    assert_eq!(
        stored[0].unit_cost.as_deref(),
        Some("80.1234"),
        "the exact average cost survives the round trip"
    );
    assert_eq!(stored[0].market_value_minor, Some(123_000));
    assert_eq!(stored[0].observed_at, first);
    assert_eq!(stored[1].isin, None);

    // A later fetch is a snapshot: what it no longer returns disappears, and
    // the bank's order is kept.
    store
        .replace_positions(
            account.id,
            vec![IncomingPosition {
                isin: Some("XX0000000002".to_owned()),
                name: "EXAMPLE BOND FUND".to_owned(),
                quantity: "10".to_owned(),
                unit_price: Some("123.81".to_owned()),
                unit_cost: Some("110".to_owned()),
                market_value_minor: Some(123_810),
                currency: Currency::EUR,
            }],
            at_micros(60),
        )
        .await
        .expect("replace");
    let stored = store.list_positions(account.id).await.expect("list");
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].isin.as_deref(), Some("XX0000000002"));
    assert_eq!(stored[0].observed_at, at_micros(60));

    // Quotes upsert per ISIN; the bank's own instant wins over the fallback.
    store
        .upsert_quotes(
            account.id,
            vec![
                IncomingQuote {
                    isin: "XX0000000002".to_owned(),
                    price: "124.00".to_owned(),
                    currency: Currency::EUR,
                    quoted_at: Some(at_micros(120)),
                },
                IncomingQuote {
                    isin: "XX0000000003".to_owned(),
                    price: "0.5".to_owned(),
                    currency: Currency::EUR,
                    quoted_at: None,
                },
            ],
            at_micros(180),
        )
        .await
        .expect("quotes");
    store
        .upsert_quotes(
            account.id,
            vec![IncomingQuote {
                isin: "XX0000000002".to_owned(),
                price: "124.0001".to_owned(),
                currency: Currency::EUR,
                quoted_at: None,
            }],
            at_micros(240),
        )
        .await
        .expect("update quote");

    let quotes = store.list_quotes(account.id).await.expect("list");
    assert_eq!(quotes.len(), 2);
    assert_eq!(quotes[0].isin, "XX0000000002");
    assert_eq!(
        quotes[0].price, "124.0001",
        "a quote keeps its exact decimals"
    );
    assert_eq!(quotes[0].currency, Currency::EUR);
    assert_eq!(quotes[0].quoted_at, at_micros(240));
    assert_eq!(quotes[1].isin, "XX0000000003");
    assert_eq!(quotes[1].quoted_at, at_micros(180));

    // Replacing the holdings keeps the quote of an instrument still held and
    // drops the quote of a sold one: a quote fetch that fails must not wipe
    // prices the account still needs.
    store
        .replace_positions(
            account.id,
            vec![IncomingPosition {
                isin: Some("XX0000000002".to_owned()),
                name: "EXAMPLE BOND FUND".to_owned(),
                quantity: "10".to_owned(),
                unit_price: Some("123.81".to_owned()),
                unit_cost: Some("110".to_owned()),
                market_value_minor: Some(123_810),
                currency: Currency::EUR,
            }],
            at_micros(300),
        )
        .await
        .expect("held snapshot");
    let quotes = store.list_quotes(account.id).await.expect("list");
    assert_eq!(quotes.len(), 1);
    assert_eq!(quotes[0].isin, "XX0000000002");

    // Positions and quotes are one snapshot: a fresh fetch that holds nothing
    // leaves no holding and no price behind.
    store
        .replace_positions(account.id, Vec::new(), at_micros(360))
        .await
        .expect("empty snapshot");
    assert!(
        store
            .list_positions(account.id)
            .await
            .expect("list")
            .is_empty()
    );
    assert!(
        store
            .list_quotes(account.id)
            .await
            .expect("list")
            .is_empty(),
        "a sold instrument keeps no quote"
    );
}

async fn account_identities(store: Arc<dyn Store>) {
    let (home, alice, bob) = household(&*store).await;
    let account = store
        .create_account(checking(home, "Alice checking", None), alice)
        .await
        .expect("account");
    let other = store
        .create_account(checking(home, "Alice savings", None), alice)
        .await
        .expect("second account");

    assert_eq!(
        store
            .account_by_identity(home, alice, "fake-bank", "remote-1")
            .await
            .expect("lookup"),
        None
    );
    store
        .bind_account_identity(home, alice, "fake-bank", "remote-1", account.id)
        .await
        .expect("bind");
    assert_eq!(
        store
            .account_by_identity(home, alice, "fake-bank", "remote-1")
            .await
            .expect("lookup"),
        Some(account.id)
    );
    // First writer wins for one login: two connections converge on one
    // account.
    let bound = store
        .bind_account_identity(home, alice, "fake-bank", "remote-1", other.id)
        .await
        .expect("rebind");
    assert_eq!(bound, account.id, "the first binding wins");

    // A bank account id is unique per login, not per household: another
    // member's own login keeps its own account for the same id.
    let bob_account = store
        .create_account(checking(home, "Bob checking", None), bob)
        .await
        .expect("bob account");
    store
        .bind_account_identity(home, bob, "fake-bank", "remote-1", bob_account.id)
        .await
        .expect("bob bind");
    assert_eq!(
        store
            .account_by_identity(home, bob, "fake-bank", "remote-1")
            .await
            .expect("lookup"),
        Some(bob_account.id)
    );
    assert_eq!(
        store
            .account_by_identity(home, alice, "fake-bank", "remote-1")
            .await
            .expect("lookup"),
        Some(account.id),
        "neither owner sees the other's account"
    );

    // Scoped by connector: another source's same id is a different account.
    assert_eq!(
        store
            .account_by_identity(home, alice, "enable-banking", "remote-1")
            .await
            .expect("lookup"),
        None
    );

    // Deleting the bound account frees the identity for the next binding.
    assert!(
        store
            .delete_account(alice, account.id)
            .await
            .expect("delete")
    );
    assert_eq!(
        store
            .account_by_identity(home, alice, "fake-bank", "remote-1")
            .await
            .expect("lookup"),
        None
    );
    store
        .bind_account_identity(home, alice, "fake-bank", "remote-1", other.id)
        .await
        .expect("bind after delete");
    assert_eq!(
        store
            .account_by_identity(home, alice, "fake-bank", "remote-1")
            .await
            .expect("lookup"),
        Some(other.id)
    );
}
