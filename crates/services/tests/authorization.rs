// SPDX-License-Identifier: AGPL-3.0-or-later
//! Authorization tests for the use cases (AC2), on every backend.
//!
//! - SQLite in memory always runs.
//! - PostgreSQL runs when `SOLDE_TEST_DATABASE_URL` points at a database the
//!   tests may create schemas in; each household gets its own schema,
//!   dropped at the end. Without the variable the PostgreSQL tests pass
//!   after printing why they skipped, except under CI (`CI` set), where
//!   they fail.
//!
//! All names, emails and labels below are fake.

use std::collections::{BTreeMap, BTreeSet};
use std::str::FromStr;
use std::sync::Arc;

use chrono::{TimeZone, Utc};
use solde_core_domain::{
    AccountId, AccountKind, BankApplicationId, CategoryColor, CategoryKind, ClaimStatus, Currency,
    Date, Money, Permission, Role, SourceState, TransactionStatus, UserId,
};
use solde_services::TransferCounterpart;
use solde_services::{
    AccountUpdate, CategoryUpdate, ColorChoice, INVITATION_TTL, MAX_AMOUNT_MINOR, NewBudgetInput,
    NewCategoryInput, NewManualAccount, NewManualTransaction, NewMemberInput, ServiceError,
    ValidationError, Viewer,
};
use solde_storage::{
    IncomingTransaction, NewAccountClaim, NewAccountSource, NewBankApplication, NewConnection,
    SqlStore, Store, Timestamp,
};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};

const PG_URL_VAR: &str = "SOLDE_TEST_DATABASE_URL";
const FAKE_HASH: &str = "$argon2id$v=19$m=19456,t=2,p=1$ZmFrZXNhbHQ$ZmFrZWhhc2hmb3J0ZXN0cw";

// --- Backends ---------------------------------------------------------

#[derive(Clone, Copy)]
enum Db {
    SqliteMemory,
    Postgres,
}

/// One fresh database (one household per instance, so one per scenario).
struct TestDb {
    store: Arc<dyn Store>,
    pg: Option<(SqlStore<sqlx::Postgres>, PgConnectOptions, String)>,
}

impl TestDb {
    /// A fresh database, or `None` (with a note) for PostgreSQL when no
    /// database is configured.
    async fn open(db: Db) -> Option<Self> {
        match db {
            Db::SqliteMemory => {
                let store = SqlStore::open_sqlite_memory().await.expect("open memory");
                Some(TestDb {
                    store: Arc::new(store),
                    pg: None,
                })
            }
            Db::Postgres => {
                let Ok(url) = std::env::var(PG_URL_VAR) else {
                    assert!(
                        std::env::var_os("CI").is_none(),
                        "{PG_URL_VAR} must be set in CI: PostgreSQL tests may not skip there"
                    );
                    eprintln!("skipping PostgreSQL services test: {PG_URL_VAR} is not set");
                    return None;
                };
                let base = PgConnectOptions::from_str(&url).expect("valid SOLDE_TEST_DATABASE_URL");
                let schema = format!("solde_svc_{}", uuid::Uuid::now_v7().simple());
                run_pg(&base, &format!("CREATE SCHEMA {schema}")).await;
                let options = base.clone().options([("search_path", schema.as_str())]);
                let store = SqlStore::connect_postgres(options.clone())
                    .await
                    .expect("connect postgres");
                Some(TestDb {
                    store: Arc::new(store.clone()),
                    pg: Some((store, base, schema)),
                })
            }
        }
    }

    /// An empty database for the next household: a new in-memory SQLite
    /// database, or the same PostgreSQL schema emptied (much faster than a
    /// new schema per household).
    async fn reset(self) -> Self {
        match self.pg {
            None => TestDb::open(Db::SqliteMemory)
                .await
                .expect("sqlite always opens"),
            Some((store, base, schema)) => {
                let options = base.clone().options([("search_path", schema.as_str())]);
                run_pg(&options, "TRUNCATE households CASCADE").await;
                TestDb {
                    store: self.store,
                    pg: Some((store, base, schema)),
                }
            }
        }
    }

    async fn close(self) {
        if let Some((store, base, schema)) = self.pg {
            store.close().await;
            run_pg(&base, &format!("DROP SCHEMA {schema} CASCADE")).await;
        }
    }
}

async fn run_pg(options: &PgConnectOptions, sql: &str) {
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(options.clone())
        .await
        .expect("connect to the test database");
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql.to_owned()))
        .execute(&pool)
        .await
        .expect("run schema statement");
    pool.close().await;
}

async fn on(db: Db, test: impl AsyncFnOnce(&dyn Store)) {
    if let Some(handle) = TestDb::open(db).await {
        test(&*handle.store).await;
        handle.close().await;
    }
}

macro_rules! on_every_backend {
    ($($name:ident),* $(,)?) => {
        mod sqlite_memory {
            $(#[tokio::test] async fn $name() { super::on(super::Db::SqliteMemory, super::$name).await; })*
        }
        mod postgres {
            $(#[tokio::test] async fn $name() { super::on(super::Db::Postgres, super::$name).await; })*
        }
    };
}

on_every_backend!(
    categories_are_shared_or_personal,
    rules_follow_their_scope_and_never_leak,
    ac2_private_and_joint_accounts,
    sharing_rules,
    bootstrap_and_invitations,
    iban_duplicates_never_leak,
    claims_never_leak_a_private_account,
    concurrent_duplicate_iban,
    concurrent_share_and_revoke,
    concurrent_delete_and_revoke,
    concurrent_transaction_and_revoke,
    concurrent_update_and_demote,
    amounts_and_ibans_are_validated,
    current_balances,
    account_edits,
    revoking_invitations,
    connections_belong_to_their_owner,
    bank_applications_belong_to_their_owner,
    transfers_never_leak_the_hidden_side,
    demoting_yourself_never_opens_a_transfer_probe,
    budgets_are_personal_and_use_visible_accounts,
);

// --- Helpers ----------------------------------------------------------

fn now() -> Timestamp {
    Utc.timestamp_opt(1_800_000_000, 0)
        .single()
        .expect("valid instant")
}

fn member(name: &str, email: &str) -> NewMemberInput {
    NewMemberInput {
        name: name.to_owned(),
        email: email.to_owned(),
        password_hash: FAKE_HASH.to_owned(),
    }
}

fn account(name: &str, currency: Currency) -> NewManualAccount {
    NewManualAccount {
        kind: AccountKind::Checking,
        name: name.to_owned(),
        iban: None,
        currency,
        balance_minor: Some(10_000),
    }
}

fn spending(minor: i64, label: &str) -> NewManualTransaction {
    NewManualTransaction {
        booking_date: Date::from_ymd(2026, 3, 14).expect("valid date"),
        value_date: None,
        amount: Money::from_minor(minor, Currency::EUR),
        label: label.to_owned(),
        status: TransactionStatus::Booked,
        category: None,
    }
}

/// Bootstraps the admin and invites each member through the real flow.
async fn household(store: &dyn Store, members: &[(&str, &str, Role)]) -> (Viewer, Vec<Viewer>) {
    let (_, admin) = solde_services::bootstrap(
        store,
        "Test home",
        member("Carol Admin", "carol@example.test"),
    )
    .await
    .expect("bootstrap");
    let admin = Viewer::load(store, admin.id).await.expect("admin viewer");
    let mut viewers = Vec::new();
    for (name, email, role) in members {
        let invite = solde_services::create_invitation(store, &admin, *role, now())
            .await
            .expect("invite");
        let user = solde_services::accept_invitation(
            store,
            invite.token.expose(),
            member(name, email),
            now(),
        )
        .await
        .expect("accept");
        viewers.push(Viewer::load(store, user.id).await.expect("viewer"));
    }
    (admin, viewers)
}

async fn visible_set(store: &dyn Store, viewer: &Viewer) -> BTreeSet<AccountId> {
    solde_services::list_accounts(store, viewer)
        .await
        .expect("list accounts")
        .into_iter()
        .map(|visible| visible.account.id)
        .collect()
}

fn assert_not_found<T>(result: Result<T, ServiceError>, what: &str) {
    expect_error(result, |err| matches!(err, ServiceError::NotFound), what);
}

fn assert_forbidden<T>(result: Result<T, ServiceError>, what: &str) {
    expect_error(result, |err| matches!(err, ServiceError::Forbidden), what);
}

fn expect_error<T>(
    result: Result<T, ServiceError>,
    ok: impl Fn(&ServiceError) -> bool,
    what: &str,
) {
    match result {
        Err(err) if ok(&err) => {}
        Err(err) => panic!("{what}: unexpected error {err:?}"),
        Ok(_) => panic!("{what}: unexpectedly succeeded"),
    }
}

// --- Scenarios --------------------------------------------------------

/// Issue #51: a transfer between Alice's private account and the joint
/// account shows up for Bob as an internal transfer whose other side he
/// cannot see, with nothing about that side; Alice sees both sides.
async fn transfers_never_leak_the_hidden_side(store: &dyn Store) {
    let (_admin, members) = household(
        store,
        &[
            ("Alice Test", "alice@example.test", Role::Member),
            ("Bob Test", "bob@example.test", Role::Member),
        ],
    )
    .await;
    let alice = members[0];
    let bob = members[1];
    let private =
        solde_services::create_account(store, &alice, account("Alice checking", Currency::EUR))
            .await
            .expect("private")
            .account;
    let joint = solde_services::create_account(store, &alice, account("Joint", Currency::EUR))
        .await
        .expect("joint")
        .account;
    solde_services::share_account(store, &alice, joint.id, bob.user_id(), Permission::Write)
        .await
        .expect("share joint");

    // Alice's bank reports the move on both accounts, a day apart.
    let connection = store
        .create_connection(NewConnection {
            household_id: alice.household_id(),
            owner_user_id: alice.user_id(),
            connector_id: "fake-bank".to_owned(),
            sealed_credentials: "sealed-fake-credentials".to_owned(),
            sealed_session: None,
        })
        .await
        .expect("connection");
    let day = |d: u8| Date::from_ymd(2026, 6, d).expect("valid date");
    for (account_id, remote, booked, minor) in [
        (private.id, "fake-out", day(3), -40_000),
        (joint.id, "fake-in", day(4), 40_000),
    ] {
        store
            .ingest_transactions(
                connection.id,
                account_id,
                vec![IncomingTransaction {
                    remote_id: Some(remote.to_owned()),
                    occurrence_index: Some(0),
                    booking_date: booked,
                    value_date: None,
                    amount: Money::from_minor(minor, Currency::EUR),
                    label: "FAKE TRANSFER".to_owned(),
                    status: TransactionStatus::Booked,
                }],
                day(1),
                day(30),
                now(),
            )
            .await
            .expect("ingest");
    }
    let on_private = solde_services::list_transactions(store, &alice, private.id, 10)
        .await
        .expect("alice private");
    let on_joint = solde_services::list_transactions(store, &bob, joint.id, 10)
        .await
        .expect("bob joint");
    let (outflow, inflow) = (on_private[0].clone(), on_joint[0].clone());

    // Bob: the other side is hidden, and nothing else is returned.
    let seen = solde_services::transfer_counterparts(store, &bob, &on_joint)
        .await
        .expect("bob view");
    assert_eq!(seen.len(), 1);
    assert_eq!(seen.get(&inflow.id), Some(&TransferCounterpart::Hidden));
    // Handing him the private transaction teaches him nothing either.
    let probed = solde_services::transfer_counterparts(store, &bob, std::slice::from_ref(&outflow))
        .await
        .expect("bob probe");
    assert!(probed.is_empty(), "{probed:?}");

    // Alice sees both sides.
    let both = [outflow.clone(), inflow.clone()];
    let seen = solde_services::transfer_counterparts(store, &alice, &both)
        .await
        .expect("alice view");
    assert_eq!(
        seen.get(&inflow.id),
        Some(&TransferCounterpart::Visible {
            account_id: private.id,
            transaction_id: outflow.id,
        })
    );
    assert_eq!(
        seen.get(&outflow.id),
        Some(&TransferCounterpart::Visible {
            account_id: joint.id,
            transaction_id: inflow.id,
        })
    );

    // Bob cannot probe Alice's private account with a manual entry on the
    // joint account (or his own): it stays an ordinary transaction.
    let bob_private =
        solde_services::create_account(store, &bob, account("Bob checking", Currency::EUR))
            .await
            .expect("bob private")
            .account;
    store
        .ingest_transactions(
            connection.id,
            private.id,
            vec![IncomingTransaction {
                remote_id: Some("fake-salary".to_owned()),
                occurrence_index: Some(0),
                booking_date: day(10),
                value_date: None,
                amount: Money::from_minor(271_828, Currency::EUR),
                label: "FAKE SALARY".to_owned(),
                status: TransactionStatus::Booked,
            }],
            day(1),
            day(30),
            now(),
        )
        .await
        .expect("salary");
    let mut probes = Vec::new();
    for account_id in [joint.id, bob_private.id] {
        let probe = NewManualTransaction {
            booking_date: day(10),
            ..spending(-271_828, "Fake probe")
        };
        probes.push(
            solde_services::create_transaction(store, &bob, account_id, probe)
                .await
                .expect("probe"),
        );
    }
    let seen = solde_services::transfer_counterparts(store, &bob, &probes)
        .await
        .expect("probe view");
    assert!(seen.is_empty(), "a manual entry probed a hidden account");

    // Once Alice shares her private account, Bob sees the other side.
    solde_services::share_account(store, &alice, private.id, bob.user_id(), Permission::Read)
        .await
        .expect("share private");
    let seen = solde_services::transfer_counterparts(store, &bob, &on_joint)
        .await
        .expect("bob view after sharing");
    assert_eq!(
        seen.get(&inflow.id),
        Some(&TransferCounterpart::Visible {
            account_id: private.id,
            transaction_id: outflow.id,
        })
    );
}

/// PR #122 review: Bob types guesses on his own account, hands it to Alice
/// and demotes himself to read, then triggers detection with another manual
/// entry. He still sees his guesses, so none may pair with Alice's private
/// account (a `counterpart: null` badge would confirm the amount).
async fn demoting_yourself_never_opens_a_transfer_probe(store: &dyn Store) {
    let (_admin, members) = household(
        store,
        &[
            ("Alice Test", "alice@example.test", Role::Member),
            ("Bob Test", "bob@example.test", Role::Member),
        ],
    )
    .await;
    let alice = members[0];
    let bob = members[1];
    let private =
        solde_services::create_account(store, &alice, account("Alice checking", Currency::EUR))
            .await
            .expect("private")
            .account;
    let joint = solde_services::create_account(store, &alice, account("Joint", Currency::EUR))
        .await
        .expect("joint")
        .account;
    solde_services::share_account(store, &alice, joint.id, bob.user_id(), Permission::Write)
        .await
        .expect("share joint");
    let probe_account =
        solde_services::create_account(store, &bob, account("Bob probe", Currency::EUR))
            .await
            .expect("probe account")
            .account;

    // A bank row on Alice's private account, hidden from Bob.
    let connection = store
        .create_connection(NewConnection {
            household_id: alice.household_id(),
            owner_user_id: alice.user_id(),
            connector_id: "fake-bank".to_owned(),
            sealed_credentials: "sealed-fake-credentials".to_owned(),
            sealed_session: None,
        })
        .await
        .expect("connection");
    let day = |d: u8| Date::from_ymd(2026, 6, d).expect("valid date");
    store
        .ingest_transactions(
            connection.id,
            private.id,
            vec![IncomingTransaction {
                remote_id: Some("fake-salary".to_owned()),
                occurrence_index: Some(0),
                booking_date: day(10),
                value_date: None,
                amount: Money::from_minor(271_828, Currency::EUR),
                label: "FAKE SALARY".to_owned(),
                status: TransactionStatus::Booked,
            }],
            day(1),
            day(30),
            now(),
        )
        .await
        .expect("salary");

    // 1. Bob types his guess while he writes on the probe account.
    let guess = NewManualTransaction {
        booking_date: day(10),
        ..spending(-271_828, "Fake guess")
    };
    let guess = solde_services::create_transaction(store, &bob, probe_account.id, guess)
        .await
        .expect("guess");
    // 2. He makes Alice an owner and demotes himself to read.
    solde_services::share_account(
        store,
        &bob,
        probe_account.id,
        alice.user_id(),
        Permission::Owner,
    )
    .await
    .expect("hand over");
    solde_services::share_account(
        store,
        &bob,
        probe_account.id,
        bob.user_id(),
        Permission::Read,
    )
    .await
    .expect("demote himself");
    // 3. Any booked manual entry reruns detection for the household.
    solde_services::create_transaction(store, &bob, joint.id, spending(-100, "Fake trigger"))
        .await
        .expect("trigger");

    // 4. The guess is still an ordinary transaction, for Bob and for Alice.
    let listed = solde_services::list_transactions(store, &bob, probe_account.id, 10)
        .await
        .expect("bob reads his guesses");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, guess.id);
    let seen = solde_services::transfer_counterparts(store, &bob, &listed)
        .await
        .expect("bob view");
    assert!(seen.is_empty(), "a demoted member probed a hidden account");
    let seen = solde_services::transfer_counterparts(store, &alice, &listed)
        .await
        .expect("alice view");
    assert!(seen.is_empty(), "the guess paired: {seen:?}");
}

/// Rules follow their scope: a personal rule never leaks onto a shared
/// account, a shared rule belongs to its account and is manageable by every
/// writer, and a read-only member cannot preview it.
async fn rules_follow_their_scope_and_never_leak(store: &dyn Store) {
    let (_admin, members) = household(
        store,
        &[
            ("Alice Test", "alice@example.test", Role::Member),
            ("Bob Test", "bob@example.test", Role::Member),
        ],
    )
    .await;
    let alice = members[0];
    let bob = members[1];

    let household_category = solde_services::list_categories(store, &alice)
        .await
        .expect("categories")
        .into_iter()
        .find(|category| category.key.as_deref() == Some("groceries"))
        .expect("default groceries");
    let personal_category = solde_services::create_personal_category(
        store,
        &alice,
        NewCategoryInput {
            name: "Alice treats".to_owned(),
            kind: CategoryKind::Expense,
            color: ColorChoice::Palette(CategoryColor::Mauve),
        },
    )
    .await
    .expect("personal category");

    // Alice's private account: her rule is personal to her.
    let private_account =
        solde_services::create_account(store, &alice, account("Alice checking", Currency::EUR))
            .await
            .expect("private account")
            .account;
    let source = solde_services::create_transaction(
        store,
        &alice,
        private_account.id,
        spending(-1_200, "CB CARREFOUR MARKET"),
    )
    .await
    .expect("source transaction");
    let rule = solde_services::create_rule(
        store,
        &alice,
        solde_services::NewRuleInput {
            transaction_id: source.id,
            category: personal_category.id,
            terms: vec!["carrefour".to_owned()],
            match_mode: solde_core_domain::RuleMatch::Any,
            priority: 10,
        },
    )
    .await
    .expect("personal rule");
    assert_eq!(
        rule.scope,
        solde_core_domain::RuleScope::Personal(alice.user_id())
    );
    assert!(
        solde_services::list_rules(store, &alice)
            .await
            .expect("list")
            .iter()
            .any(|listed| listed.id == rule.id)
    );
    assert!(
        solde_services::list_rules(store, &bob)
            .await
            .expect("list")
            .iter()
            .all(|listed| listed.id != rule.id),
        "Bob never sees Alice's personal rule"
    );
    assert_not_found(
        solde_services::preview_rule(store, &bob, rule.id).await,
        "Bob previewing Alice's personal rule",
    );
    // A word absent from the label is refused: no probing.
    let refused = solde_services::create_rule(
        store,
        &alice,
        solde_services::NewRuleInput {
            transaction_id: source.id,
            category: personal_category.id,
            terms: vec!["inconnu".to_owned()],
            match_mode: solde_core_domain::RuleMatch::Any,
            priority: 10,
        },
    )
    .await;
    expect_error(
        refused,
        |err| matches!(err, ServiceError::Invalid(ValidationError::InvalidRuleTerm)),
        "a word absent from the label",
    );

    // A shared account: the rule belongs to the account, and Bob (Write) can
    // manage it.
    let shared =
        solde_services::create_account(store, &alice, account("Joint account", Currency::EUR))
            .await
            .expect("shared account")
            .account;
    solde_services::share_account(store, &alice, shared.id, bob.user_id(), Permission::Write)
        .await
        .expect("share");
    let shared_source = solde_services::create_transaction(
        store,
        &alice,
        shared.id,
        spending(-2_000, "CB CARREFOUR CITY"),
    )
    .await
    .expect("shared source");
    let shared_rule = solde_services::create_rule(
        store,
        &alice,
        solde_services::NewRuleInput {
            transaction_id: shared_source.id,
            category: household_category.id,
            terms: vec!["carrefour".to_owned()],
            match_mode: solde_core_domain::RuleMatch::Any,
            priority: 10,
        },
    )
    .await
    .expect("shared rule");
    assert_eq!(
        shared_rule.scope,
        solde_core_domain::RuleScope::Account(shared.id)
    );
    // Bob sees it and can change it.
    assert!(
        solde_services::list_rules(store, &bob)
            .await
            .expect("list")
            .iter()
            .any(|listed| listed.id == shared_rule.id)
    );
    let renamed = solde_services::update_rule(
        store,
        &bob,
        shared_rule.id,
        solde_services::RuleUpdate {
            priority: Some(20),
            ..solde_services::RuleUpdate::default()
        },
    )
    .await
    .expect("Bob updates the shared rule");
    assert_eq!(renamed.priority, 20);

    // Preview and apply only touch uncategorized transactions.
    let uncategorized = solde_services::create_transaction(
        store,
        &alice,
        shared.id,
        spending(-1_000, "CARREFOUR MARKET"),
    )
    .await
    .expect("uncategorized");
    let manual = solde_services::create_transaction(
        store,
        &alice,
        shared.id,
        solde_services::NewManualTransaction {
            category: Some(household_category.id),
            ..spending(-500, "CARREFOUR MANUAL")
        },
    )
    .await
    .expect("manual");
    let preview = solde_services::preview_rule(store, &bob, shared_rule.id)
        .await
        .expect("preview");
    // The source transaction is still uncategorized and matches too; the
    // manually categorized one is never listed.
    assert_eq!(preview.transactions.len(), 2);
    assert!(
        preview
            .transactions
            .iter()
            .any(|transaction| transaction.id == uncategorized.id)
    );
    assert!(
        preview
            .transactions
            .iter()
            .all(|transaction| transaction.id != manual.id)
    );
    assert_eq!(
        solde_services::apply_rule(store, &bob, shared_rule.id)
            .await
            .expect("apply"),
        2
    );
    assert_eq!(
        solde_services::list_transactions(store, &alice, shared.id, 10)
            .await
            .expect("list")
            .into_iter()
            .find(|transaction| transaction.id == uncategorized.id)
            .expect("transaction")
            .category_source,
        solde_core_domain::CategorySource::Rule
    );
    assert_eq!(
        solde_services::list_transactions(store, &alice, shared.id, 10)
            .await
            .expect("list")
            .into_iter()
            .find(|transaction| transaction.id == manual.id)
            .expect("transaction")
            .category_source,
        solde_core_domain::CategorySource::Manual
    );

    // A read-only member cannot manage a shared rule.
    let read_only =
        solde_services::create_account(store, &alice, account("Read-only shared", Currency::EUR))
            .await
            .expect("account")
            .account;
    solde_services::share_account(store, &alice, read_only.id, bob.user_id(), Permission::Read)
        .await
        .expect("share read-only");
    let read_only_source = solde_services::create_transaction(
        store,
        &alice,
        read_only.id,
        spending(-300, "CARREFOUR SHARED"),
    )
    .await
    .expect("source");
    let read_only_rule = solde_services::create_rule(
        store,
        &alice,
        solde_services::NewRuleInput {
            transaction_id: read_only_source.id,
            category: household_category.id,
            terms: vec!["carrefour".to_owned()],
            match_mode: solde_core_domain::RuleMatch::Any,
            priority: 10,
        },
    )
    .await
    .expect("rule");
    assert_not_found(
        solde_services::preview_rule(store, &bob, read_only_rule.id).await,
        "Bob previewing a read-only account rule",
    );
    assert_not_found(
        solde_services::delete_rule(store, &bob, read_only_rule.id).await,
        "Bob deleting a read-only account rule",
    );
}

/// Categories: the default catalog, personal ones private to their owner,
/// the household ones shared, and a promotion that keeps the id.
async fn categories_are_shared_or_personal(store: &dyn Store) {
    let (admin, members) = household(
        store,
        &[
            ("Alice Test", "alice@example.test", Role::Member),
            ("Bob Test", "bob@example.test", Role::Member),
        ],
    )
    .await;
    let alice = members[0];
    let bob = members[1];

    // Every member starts with the default catalog, seeded once.
    let alice_list = solde_services::list_categories(store, &alice)
        .await
        .expect("list");
    assert_eq!(
        alice_list.len(),
        solde_categorization::default_categories().len(),
        "the default catalog is seeded"
    );
    assert!(
        alice_list
            .iter()
            .any(|c| c.key.as_deref() == Some("groceries"))
    );
    assert_eq!(
        solde_services::list_categories(store, &bob)
            .await
            .expect("list")
            .len(),
        alice_list.len(),
        "seeding is idempotent"
    );

    // Alice creates a personal category; Bob never sees it in his picker.
    let personal = solde_services::create_personal_category(
        store,
        &alice,
        NewCategoryInput {
            name: "Vinted sale".to_owned(),
            kind: CategoryKind::Income,
            color: ColorChoice::Palette(CategoryColor::Teal),
        },
    )
    .await
    .expect("personal category");
    assert!(
        solde_services::list_categories(store, &bob)
            .await
            .expect("bob list")
            .iter()
            .all(|category| category.id != personal.id)
    );
    assert_not_found(
        solde_services::update_category(
            store,
            &bob,
            personal.id,
            CategoryUpdate {
                name: Some("Hijacked".to_owned()),
                ..CategoryUpdate::default()
            },
        )
        .await,
        "another member's personal category never leaks",
    );

    // Alice shares an account with Bob (write) and categorizes one entry.
    let account =
        solde_services::create_account(store, &alice, account("Joint account", Currency::EUR))
            .await
            .expect("account")
            .account;
    solde_services::share_account(store, &alice, account.id, bob.user_id(), Permission::Write)
        .await
        .expect("share");
    let transaction = solde_services::create_transaction(
        store,
        &alice,
        account.id,
        NewManualTransaction {
            category: Some(personal.id),
            ..spending(-1_000, "Fake sale")
        },
    )
    .await
    .expect("categorize on creation");
    assert_eq!(transaction.category, Some(personal.id));

    // Bob sees the same category on the shared transaction, but cannot pick it.
    let seen = solde_services::list_transactions(store, &bob, account.id, 10)
        .await
        .expect("bob reads the shared account");
    assert_eq!(seen[0].category, Some(personal.id));
    assert_not_found(
        solde_services::create_transaction(
            store,
            &bob,
            account.id,
            NewManualTransaction {
                category: Some(personal.id),
                ..spending(-1_000, "Fake copy")
            },
        )
        .await,
        "Bob cannot pick Alice's personal category",
    );
    assert_not_found(
        solde_services::categorize_transaction(store, &bob, transaction.id, Some(personal.id))
            .await,
        "Bob cannot reclassify with Alice's personal category",
    );

    // Only an admin promotes, and the id does not change.
    assert_forbidden(
        solde_services::create_household_category(
            store,
            &alice,
            NewCategoryInput {
                name: "Shared".to_owned(),
                kind: CategoryKind::Expense,
                color: ColorChoice::Palette(CategoryColor::Pine),
            },
        )
        .await,
        "a member cannot create a household category",
    );
    assert_forbidden(
        solde_services::promote_category(store, &alice, personal.id, transaction.id).await,
        "a member cannot promote",
    );
    // The admin must see the transaction the category appears on.
    assert_not_found(
        solde_services::promote_category(store, &admin, personal.id, transaction.id).await,
        "the admin cannot promote from a transaction they cannot see",
    );
    solde_services::share_account(store, &alice, account.id, admin.user_id(), Permission::Read)
        .await
        .expect("share with the admin");
    let promoted = solde_services::promote_category(store, &admin, personal.id, transaction.id)
        .await
        .expect("promote");
    assert_eq!(promoted.id, personal.id);
    assert!(
        solde_services::list_categories(store, &bob)
            .await
            .expect("bob list")
            .iter()
            .any(|category| category.id == personal.id)
    );

    // Archiving hides it from the pickers but keeps it on the transaction.
    solde_services::archive_category(store, &admin, personal.id)
        .await
        .expect("archive");
    assert!(
        solde_services::list_categories(store, &bob)
            .await
            .expect("bob list")
            .iter()
            .all(|category| category.id != personal.id)
    );
    assert_eq!(
        store
            .get_transaction(transaction.id)
            .await
            .expect("get")
            .expect("exists")
            .category,
        Some(personal.id)
    );
    assert_eq!(
        solde_services::list_all_categories(store, &admin)
            .await
            .expect("admin view")
            .iter()
            .filter(|category| category.id == personal.id && category.archived)
            .count(),
        1,
        "the admin view still shows archived categories"
    );
    // Restoring offers it again, same id.
    let restored = solde_services::restore_category(store, &admin, personal.id)
        .await
        .expect("restore");
    assert!(!restored.archived);
    assert_eq!(restored.id, personal.id);
    assert!(
        solde_services::list_categories(store, &bob)
            .await
            .expect("bob list")
            .iter()
            .any(|category| category.id == personal.id)
    );
    assert_forbidden(
        solde_services::list_all_categories(store, &bob).await,
        "members have no management view",
    );

    // Clearing the shared categorization needs Write only, even though the
    // category was Alice's personal one.
    let cleared = solde_services::categorize_transaction(store, &bob, transaction.id, None)
        .await
        .expect("a writer may clear the shared category");
    assert_eq!(cleared.category, None);
}

/// A bank connection is its owner's only: another member, the admin
/// included, cannot list, read, schedule, dismiss or delete it, and gets the
/// same `NotFound` as for an unknown id.
async fn connections_belong_to_their_owner(store: &dyn Store) {
    let (admin, members) =
        household(store, &[("Alice Test", "alice@example.test", Role::Member)]).await;
    let alice = members[0];
    let connection = store
        .create_connection(NewConnection {
            household_id: alice.household_id(),
            owner_user_id: alice.user_id(),
            connector_id: "fake-bank".to_owned(),
            sealed_credentials: "sealed-fake-credentials".to_owned(),
            sealed_session: None,
        })
        .await
        .expect("connection");
    let unknown = solde_core_domain::ConnectionId::from_u128(0xdead);
    let consent_expiry = now() + chrono::Duration::days(30);
    assert!(
        store
            .set_connection_consent_expiry(connection.id, Some(consent_expiry))
            .await
            .expect("set expiry")
    );

    let listed = solde_services::list_connections(store, &alice)
        .await
        .expect("list");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].connection.id, connection.id);
    assert_eq!(listed[0].schedule, None);
    assert_eq!(listed[0].active_job, None);
    assert_eq!(listed[0].consent_valid_until, Some(consent_expiry));
    assert!(
        solde_services::list_connections(store, &admin)
            .await
            .expect("admin list")
            .is_empty(),
        "the admin role grants no access to a member's connection"
    );

    for (id, what) in [(connection.id, "another member's"), (unknown, "unknown")] {
        assert_not_found(
            solde_services::get_connection(store, &admin, id).await,
            what,
        );
        assert_not_found(
            solde_services::set_connection_schedule(store, &admin, id, 21_600, true).await,
            what,
        );
        assert_not_found(
            solde_services::dismiss_source_proposal(store, &admin, id).await,
            what,
        );
        assert_not_found(
            solde_services::delete_connection(store, &admin, id).await,
            what,
        );
    }

    // The schedule: bounded, then stored and read back.
    for bad in [0, 59 * 60, 8 * 24 * 60 * 60] {
        expect_error(
            solde_services::set_connection_schedule(store, &alice, connection.id, bad, true).await,
            |err| matches!(err, ServiceError::Invalid(ValidationError::InvalidInterval)),
            "interval out of range",
        );
    }
    let schedule =
        solde_services::set_connection_schedule(store, &alice, connection.id, 7_200, false)
            .await
            .expect("schedule");
    assert_eq!(schedule.interval_seconds, 7_200);
    assert!(!schedule.enabled);
    assert_eq!(
        solde_services::get_connection(store, &alice, connection.id)
            .await
            .expect("read")
            .schedule,
        Some(schedule)
    );

    // No proposal stands while the direct connector works.
    expect_error(
        solde_services::dismiss_source_proposal(store, &alice, connection.id).await,
        |err| matches!(err, ServiceError::Conflict),
        "nothing to dismiss",
    );
    store
        .set_direct_broken_since(connection.id, Some(now()))
        .await
        .expect("broken");
    solde_services::dismiss_source_proposal(store, &alice, connection.id)
        .await
        .expect("dismiss");
    assert!(
        solde_services::get_connection(store, &alice, connection.id)
            .await
            .expect("read")
            .source
            .proposal_dismissed
    );

    // A job is read by its connection's owner only.
    let job = store
        .ensure_sync_job(solde_storage::NewSyncJob {
            connection_id: connection.id,
            household_id: alice.household_id(),
            requested_by: None,
            trigger: solde_core_domain::SyncTriggerKind::Scheduled,
        })
        .await
        .expect("job");
    assert_eq!(
        solde_services::get_sync_job(store, &alice, job.id)
            .await
            .expect("owner reads")
            .id,
        job.id
    );
    assert_not_found(
        solde_services::get_sync_job(store, &admin, job.id).await,
        "another member's job",
    );

    solde_services::delete_connection(store, &alice, connection.id)
        .await
        .expect("delete");
    assert_not_found(
        solde_services::get_connection(store, &alice, connection.id).await,
        "deleted",
    );
}

/// A bank application is its owner's only: another member cannot list, read
/// or delete it, and gets the same `NotFound` as for an unknown id. An
/// application still used by a connection cannot be deleted silently.
async fn bank_applications_belong_to_their_owner(store: &dyn Store) {
    let (admin, members) =
        household(store, &[("Alice Test", "alice@example.test", Role::Member)]).await;
    let alice = members[0];
    let application = store
        .create_bank_application(NewBankApplication {
            household_id: alice.household_id(),
            owner_user_id: alice.user_id(),
            connector_id: "enable-banking".to_owned(),
            name: "Family application".to_owned(),
            sealed_credentials: "sealed-fake-application".to_owned(),
        })
        .await
        .expect("application");
    let unknown = BankApplicationId::from_u128(0xdead);

    let listed = solde_services::list_bank_applications(store, &alice)
        .await
        .expect("list");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, application.id);
    assert!(
        solde_services::list_bank_applications(store, &admin)
            .await
            .expect("admin list")
            .is_empty(),
        "the admin role grants no access to a member's application"
    );

    for (id, what) in [(application.id, "another member's"), (unknown, "unknown")] {
        assert_not_found(
            solde_services::get_bank_application(store, &admin, id).await,
            what,
        );
        assert_not_found(
            solde_services::delete_bank_application(store, &admin, id).await,
            what,
        );
    }

    // A connection reusing the application keeps it alive.
    let connection = store
        .create_connection(NewConnection {
            household_id: alice.household_id(),
            owner_user_id: alice.user_id(),
            connector_id: "enable-banking".to_owned(),
            sealed_credentials: "sealed-fake-credentials".to_owned(),
            sealed_session: None,
        })
        .await
        .expect("connection");
    store
        .set_connection_application(connection.id, Some(application.id))
        .await
        .expect("link");
    expect_error(
        solde_services::delete_bank_application(store, &alice, application.id).await,
        |err| matches!(err, ServiceError::Conflict),
        "an application still in use",
    );

    store
        .set_connection_application(connection.id, None)
        .await
        .expect("unlink");
    solde_services::delete_bank_application(store, &alice, application.id)
        .await
        .expect("delete");
    assert_not_found(
        solde_services::get_bank_application(store, &alice, application.id).await,
        "deleted",
    );
}

/// AC2: Alice and Bob each have a private account and share a joint one.
async fn ac2_private_and_joint_accounts(store: &dyn Store) {
    let (admin, members) = household(
        store,
        &[
            ("Alice Test", "alice@example.test", Role::Member),
            ("Bob Test", "bob@example.test", Role::Member),
        ],
    )
    .await;
    let (alice, bob) = (&members[0], &members[1]);
    let s = store;

    let alice_private = solde_services::create_account(s, alice, account("Alice", Currency::EUR))
        .await
        .expect("alice private");
    assert_eq!(alice_private.permission, Permission::Owner);
    let alice_private = alice_private.account.id;
    let bob_private = solde_services::create_account(s, bob, account("Bob", Currency::EUR))
        .await
        .expect("bob private")
        .account
        .id;
    let joint = solde_services::create_account(s, alice, account("Joint", Currency::EUR))
        .await
        .expect("joint")
        .account
        .id;
    solde_services::create_transaction(s, alice, alice_private, spending(-1_250, "Groceries"))
        .await
        .expect("alice spends");
    solde_services::share_account(s, alice, joint, bob.user_id(), Permission::Read)
        .await
        .expect("share joint read");

    // Each sees their private account and the joint one, never the other's.
    assert_eq!(
        visible_set(s, alice).await,
        BTreeSet::from([alice_private, joint])
    );
    assert_eq!(
        visible_set(s, bob).await,
        BTreeSet::from([bob_private, joint])
    );
    let bob_view = solde_services::get_account(s, bob, joint)
        .await
        .expect("joint visible to bob");
    assert_eq!(bob_view.permission, Permission::Read);

    // Bob gets NotFound, exactly like for an account that does not exist.
    let ghost = AccountId::from_u128(uuid::Uuid::now_v7().as_u128());
    for id in [alice_private, ghost] {
        assert_not_found(solde_services::get_account(s, bob, id).await, "get");
        assert_not_found(
            solde_services::list_transactions(s, bob, id, 50).await,
            "list transactions",
        );
        assert_not_found(
            solde_services::create_transaction(s, bob, id, spending(-1, "Probe")).await,
            "create transaction",
        );
        assert_not_found(solde_services::delete_account(s, bob, id).await, "delete");
        assert_not_found(
            solde_services::share_account(s, bob, id, bob.user_id(), Permission::Owner).await,
            "share to self",
        );
        assert_not_found(
            solde_services::list_account_access(s, bob, id).await,
            "list access",
        );
    }

    // Read on the joint account: consult yes, write no.
    solde_services::list_transactions(s, bob, joint, 50)
        .await
        .expect("bob reads joint");
    assert_forbidden(
        solde_services::create_transaction(s, bob, joint, spending(-500, "Coffee")).await,
        "read-only create",
    );
    assert_forbidden(
        solde_services::delete_account(s, bob, joint).await,
        "read-only delete",
    );
    assert_forbidden(
        solde_services::share_account(s, bob, joint, bob.user_id(), Permission::Owner).await,
        "read-only self-promotion",
    );

    // Write on the joint account: manual transactions yes, delete no.
    solde_services::share_account(s, alice, joint, bob.user_id(), Permission::Write)
        .await
        .expect("upgrade bob");
    let coffee = solde_services::create_transaction(s, bob, joint, spending(-500, "  Coffee "))
        .await
        .expect("bob writes joint");
    assert_eq!(coffee.label, "Coffee", "label trimmed");
    assert_eq!(coffee.amount.amount_minor(), -500);
    let seen_by_alice = solde_services::list_transactions(s, alice, joint, 50)
        .await
        .expect("alice reads joint");
    assert_eq!(seen_by_alice, vec![coffee]);
    assert_forbidden(
        solde_services::delete_account(s, bob, joint).await,
        "write delete",
    );

    // The admin role grants no visibility.
    assert!(visible_set(s, &admin).await.is_empty());
    for id in [alice_private, bob_private, joint] {
        assert_not_found(
            solde_services::get_account(s, &admin, id).await,
            "admin get",
        );
        assert_not_found(
            solde_services::list_transactions(s, &admin, id, 50).await,
            "admin transactions",
        );
    }

    // Validation.
    let usd = Money::from_minor(-100, Currency::USD);
    let mismatch = NewManualTransaction {
        amount: usd,
        ..spending(0, "Mismatch")
    };
    assert!(matches!(
        solde_services::create_transaction(s, alice, joint, mismatch).await,
        Err(ServiceError::Invalid(ValidationError::CurrencyMismatch))
    ));
    assert!(matches!(
        solde_services::create_transaction(s, alice, joint, spending(-1, "   ")).await,
        Err(ServiceError::Invalid(ValidationError::EmptyLabel))
    ));
    assert!(matches!(
        solde_services::list_transactions(s, alice, joint, 0).await,
        Err(ServiceError::Invalid(ValidationError::InvalidLimit))
    ));
    assert!(matches!(
        solde_services::create_account(s, alice, account("  ", Currency::EUR)).await,
        Err(ServiceError::Invalid(ValidationError::EmptyName))
    ));

    // Owners delete; the account then disappears for everyone.
    solde_services::delete_account(s, alice, joint)
        .await
        .expect("owner deletes");
    assert_not_found(solde_services::get_account(s, bob, joint).await, "deleted");
    assert_eq!(visible_set(s, bob).await, BTreeSet::from([bob_private]));
}

async fn sharing_rules(store: &dyn Store) {
    let (_, members) = household(
        store,
        &[
            ("Alice Test", "alice@example.test", Role::Member),
            ("Bob Test", "bob@example.test", Role::Member),
        ],
    )
    .await;
    let (alice, bob) = (&members[0], &members[1]);
    let s = store;
    let joint = solde_services::create_account(s, alice, account("Joint", Currency::EUR))
        .await
        .expect("joint")
        .account
        .id;

    // Sharing to a member that does not exist fails without side effect.
    let stranger = UserId::from_u128(uuid::Uuid::now_v7().as_u128());
    assert_not_found(
        solde_services::share_account(s, alice, joint, stranger, Permission::Read).await,
        "share to stranger",
    );
    assert_not_found(
        solde_services::revoke_access(s, alice, joint, bob.user_id()).await,
        "revoke a grant that does not exist",
    );
    assert_eq!(
        solde_services::list_account_access(s, alice, joint)
            .await
            .expect("access")
            .len(),
        1
    );

    // The last owner can neither leave nor demote themselves.
    assert!(matches!(
        solde_services::revoke_access(s, alice, joint, alice.user_id()).await,
        Err(ServiceError::LastOwner)
    ));
    assert!(matches!(
        solde_services::share_account(s, alice, joint, alice.user_id(), Permission::Read).await,
        Err(ServiceError::LastOwner)
    ));

    // With a second owner, Alice can leave; the account then vanishes for her.
    solde_services::share_account(s, alice, joint, bob.user_id(), Permission::Owner)
        .await
        .expect("bob co-owner");
    solde_services::revoke_access(s, alice, joint, alice.user_id())
        .await
        .expect("alice leaves");
    assert_not_found(solde_services::get_account(s, alice, joint).await, "left");
    let access = solde_services::list_account_access(s, bob, joint)
        .await
        .expect("bob lists access");
    assert_eq!(access.len(), 1);
    assert_eq!(access[0].user_id, bob.user_id());

    // Error texts carry no personal data.
    for err in [
        ServiceError::NotFound,
        ServiceError::Forbidden,
        ServiceError::LastOwner,
        ServiceError::EmailTaken,
        ServiceError::DuplicateIban,
        ServiceError::Invalid(ValidationError::InvalidEmail),
    ] {
        let text = err.to_string();
        for personal in ["alice", "bob", "@", "Joint"] {
            assert!(!text.contains(personal), "{text}");
        }
    }
}

async fn bootstrap_and_invitations(store: &dyn Store) {
    assert!(!solde_services::is_bootstrapped(store).await.expect("fresh"));
    assert!(matches!(
        solde_services::bootstrap(store, "Home", member("Carol", "not-an-email")).await,
        Err(ServiceError::Invalid(ValidationError::InvalidEmail))
    ));
    let (_, admin) = solde_services::bootstrap(
        store,
        " Home ",
        member(" Carol Admin ", " Carol@Example.TEST "),
    )
    .await
    .expect("bootstrap");
    assert_eq!(admin.role, Role::Admin);
    assert_eq!(admin.name, "Carol Admin");
    assert!(solde_services::is_bootstrapped(store).await.expect("done"));
    let credentials = store
        .find_credentials("carol@example.test")
        .await
        .expect("find")
        .expect("email stored normalized");
    assert_eq!(credentials.user.id, admin.id);
    assert!(matches!(
        solde_services::bootstrap(store, "Other", member("Eve", "eve@example.test")).await,
        Err(ServiceError::AlreadyBootstrapped)
    ));

    let admin = Viewer::load(store, admin.id).await.expect("admin");
    let invite = solde_services::create_invitation(store, &admin, Role::Member, now())
        .await
        .expect("invite");
    assert_eq!(invite.invitation.expires_at, now() + INVITATION_TTL);
    assert_ne!(invite.token.hash(), invite.token.expose());

    // Unknown token, then a taken email (case-insensitively): the
    // invitation stays usable.
    assert_not_found(
        solde_services::accept_invitation(store, "wrong", member("Bob", "bob@example.test"), now())
            .await,
        "wrong token",
    );
    assert!(matches!(
        solde_services::accept_invitation(
            store,
            invite.token.expose(),
            member("Bob", "CAROL@example.test"),
            now()
        )
        .await,
        Err(ServiceError::EmailTaken)
    ));
    let bob = solde_services::accept_invitation(
        store,
        invite.token.expose(),
        member("Bob Test", "bob@example.test"),
        now(),
    )
    .await
    .expect("accept");
    assert_eq!(bob.role, Role::Member);
    assert_eq!(bob.household_id, admin.household_id());
    assert_not_found(
        solde_services::accept_invitation(
            store,
            invite.token.expose(),
            member("Dan", "dan@example.test"),
            now(),
        )
        .await,
        "used token",
    );

    // Expired invitations are refused.
    let late = solde_services::create_invitation(store, &admin, Role::Admin, now())
        .await
        .expect("invite");
    assert_not_found(
        solde_services::accept_invitation(
            store,
            late.token.expose(),
            member("Dan", "dan@example.test"),
            now() + INVITATION_TTL,
        )
        .await,
        "expired token",
    );

    // Only admins invite or list invitations; every member lists members.
    let bob = Viewer::load(store, bob.id).await.expect("bob");
    assert_forbidden(
        solde_services::create_invitation(store, &bob, Role::Admin, now()).await,
        "member invites",
    );
    assert_forbidden(
        solde_services::list_invitations(store, &bob).await,
        "member lists invitations",
    );
    assert_eq!(
        solde_services::list_invitations(store, &admin)
            .await
            .expect("admin lists")
            .len(),
        2
    );
    let names: Vec<String> = solde_services::list_users(store, &bob)
        .await
        .expect("users")
        .into_iter()
        .map(|user| user.name)
        .collect();
    assert_eq!(names, ["Carol Admin", "Bob Test"]);
    assert_not_found(
        Viewer::load(store, UserId::from_u128(uuid::Uuid::now_v7().as_u128())).await,
        "unknown viewer",
    );
}

/// Only owners edit an account; everyone else learns nothing new.
async fn account_edits(store: &dyn Store) {
    let (admin, members) = household(
        store,
        &[
            ("Alice Test", "alice@example.test", Role::Member),
            ("Bob Test", "bob@example.test", Role::Member),
            ("Dan Test", "dan@example.test", Role::Member),
        ],
    )
    .await;
    let (alice, bob, dan) = (&members[0], &members[1], &members[2]);
    let s = store;
    let private = solde_services::create_account(s, alice, account("Alice", Currency::EUR))
        .await
        .expect("private")
        .account;
    let joint = solde_services::create_account(s, alice, account("Joint", Currency::EUR))
        .await
        .expect("joint")
        .account;
    solde_services::share_account(s, alice, joint.id, bob.user_id(), Permission::Write)
        .await
        .expect("share write");
    solde_services::share_account(s, alice, joint.id, dan.user_id(), Permission::Read)
        .await
        .expect("share read");
    solde_services::create_transaction(s, alice, private.id, spending(-2_550, "Fake grocer"))
        .await
        .expect("spend");

    let rename = |name: &str| AccountUpdate {
        name: Some(name.to_owned()),
        balance_minor: None,
    };
    let rebalance = |balance: Option<i64>| AccountUpdate {
        name: None,
        balance_minor: Some(balance),
    };

    // The owner renames: the balance and IBAN stay.
    let renamed = solde_services::update_account(s, alice, private.id, rename("  Alice main  "))
        .await
        .expect("rename");
    assert_eq!(renamed.account.name, "Alice main");
    assert_eq!(renamed.account.balance, private.balance);
    assert_eq!(renamed.account.iban, private.iban);
    assert_eq!(renamed.permission, Permission::Owner);
    assert_eq!(renamed.current_balance_minor, Some(10_000 - 2_550));

    // The current balance follows a new opening balance, and is unknown
    // again once the opening balance is cleared.
    let moved = solde_services::update_account(s, alice, private.id, rebalance(Some(50_000)))
        .await
        .expect("set balance");
    assert_eq!(moved.account.name, "Alice main", "name kept");
    assert_eq!(moved.current_balance_minor, Some(50_000 - 2_550));
    let cleared = solde_services::update_account(s, alice, private.id, rebalance(None))
        .await
        .expect("clear balance");
    assert_eq!(cleared.account.balance, None);
    assert_eq!(cleared.current_balance_minor, None);
    let restored = solde_services::update_account(s, alice, private.id, rebalance(Some(-300)))
        .await
        .expect("set again");
    assert_eq!(restored.current_balance_minor, Some(-300 - 2_550));
    assert_eq!(
        solde_services::get_account(s, alice, private.id)
            .await
            .expect("get")
            .current_balance_minor,
        Some(-2_850)
    );

    // Same validation as at creation.
    for (update, what) in [
        (rename("   "), "blank name"),
        (rename(&"x".repeat(201)), "long name"),
        (rebalance(Some(MAX_AMOUNT_MINOR + 1)), "balance too high"),
        (rebalance(Some(-MAX_AMOUNT_MINOR - 1)), "balance too low"),
    ] {
        expect_error(
            solde_services::update_account(s, alice, private.id, update).await,
            |err| matches!(err, ServiceError::Invalid(_)),
            what,
        );
    }
    assert!(
        solde_services::update_account(s, alice, private.id, rebalance(Some(MAX_AMOUNT_MINOR)))
            .await
            .is_ok(),
        "the largest balance is accepted"
    );

    // Write and Read sharers see the joint account but cannot edit it.
    assert_forbidden(
        solde_services::update_account(s, bob, joint.id, rename("Bob's now")).await,
        "write sharer edits",
    );
    assert_forbidden(
        solde_services::update_account(s, dan, joint.id, rebalance(None)).await,
        "read sharer edits",
    );
    // An account the viewer cannot see answers exactly like a missing one,
    // and stays as it was.
    let unknown = AccountId::from_u128(uuid::Uuid::now_v7().as_u128());
    for (viewer, id, what) in [
        (bob, private.id, "bob edits alice's private account"),
        (dan, private.id, "dan edits alice's private account"),
        (bob, unknown, "bob edits an unknown account"),
        // The admin role grants no access: the admin learns nothing either.
        (
            &admin,
            private.id,
            "the admin edits alice's private account",
        ),
        (&admin, unknown, "the admin edits an unknown account"),
    ] {
        assert_not_found(
            solde_services::update_account(s, viewer, id, rename("Taken over")).await,
            what,
        );
        assert_not_found(
            solde_services::update_account(s, viewer, id, rebalance(None)).await,
            what,
        );
    }
    let after = solde_services::get_account(s, alice, private.id)
        .await
        .expect("get");
    assert_eq!(after.account.name, "Alice main");
    assert_eq!(
        after.account.balance,
        Some(Money::from_minor(MAX_AMOUNT_MINOR, Currency::EUR))
    );
    assert!(!visible_set(s, bob).await.contains(&private.id));
    // Bob's view of the joint account is unchanged by Alice's edits to it.
    solde_services::update_account(s, alice, joint.id, rename("Household"))
        .await
        .expect("rename joint");
    let seen = solde_services::get_account(s, bob, joint.id)
        .await
        .expect("bob sees joint");
    assert_eq!(seen.account.name, "Household");
    assert_eq!(seen.permission, Permission::Write);
}

/// Admins revoke pending invitations; a revoked token no longer works.
async fn revoking_invitations(store: &dyn Store) {
    let (admin, members) =
        household(store, &[("Bob Test", "bob@example.test", Role::Member)]).await;
    let bob = &members[0];
    let s = store;
    let pending = solde_services::create_invitation(s, &admin, Role::Member, now())
        .await
        .expect("invite");
    let id = pending.invitation.id;

    assert_forbidden(
        solde_services::revoke_invitation(s, bob, id).await,
        "member revokes",
    );
    solde_services::revoke_invitation(s, &admin, id)
        .await
        .expect("revoke");
    assert_not_found(
        solde_services::accept_invitation(
            s,
            pending.token.expose(),
            member("Dan", "dan@example.test"),
            now(),
        )
        .await,
        "revoked token",
    );
    assert_not_found(
        solde_services::revoke_invitation(s, &admin, id).await,
        "revoke twice",
    );
    assert_not_found(
        solde_services::revoke_invitation(s, &admin, uuid::Uuid::now_v7()).await,
        "unknown invitation",
    );

    // Bob's own invitation was used: it stays, and so does Bob.
    let used = solde_services::list_invitations(s, &admin)
        .await
        .expect("list");
    assert_eq!(used.len(), 1, "the revoked one is gone");
    expect_error(
        solde_services::revoke_invitation(s, &admin, used[0].id).await,
        |err| matches!(err, ServiceError::InvitationAccepted),
        "revoke a used invitation",
    );
    assert_eq!(
        solde_services::list_users(s, &admin)
            .await
            .expect("users")
            .len(),
        2
    );
}

/// Fake IBAN (repository convention: `FR76`, zeros, valid checksum).
const FAKE_IBAN: &str = "FR76 0000 0000 0000 0000 0000 000";

fn with_iban(name: &str, iban: &str) -> NewManualAccount {
    NewManualAccount {
        iban: Some(iban.to_owned()),
        ..account(name, Currency::EUR)
    }
}

/// A duplicate IBAN is refused only among the accounts the viewer can see,
/// so it never reveals another member's private account.
async fn iban_duplicates_never_leak(store: &dyn Store) {
    let (_, members) = household(
        store,
        &[
            ("Alice Test", "alice@example.test", Role::Member),
            ("Bob Test", "bob@example.test", Role::Member),
        ],
    )
    .await;
    let (alice, bob) = (&members[0], &members[1]);
    let s = store;

    let alice_private = solde_services::create_account(s, alice, with_iban("Alice", FAKE_IBAN))
        .await
        .expect("alice private")
        .account
        .id;
    // Bob cannot see Alice's account: the same IBAN is accepted for him,
    // exactly like an unused one.
    let bob_copy =
        solde_services::create_account(s, bob, with_iban("Bob", "fr7600000000000000000000000"))
            .await
            .expect("same IBAN, invisible account: accepted");
    assert_eq!(bob_copy.permission, Permission::Owner);
    let unused = solde_services::create_account(
        s,
        bob,
        with_iban("Bob other", "FR76 0000 0000 0000 0000 0000 097"),
    )
    .await
    .expect("unused IBAN");
    assert_eq!(unused.permission, bob_copy.permission);
    // Alice sees her own account: re-adding the IBAN is a duplicate.
    expect_error(
        solde_services::create_account(s, alice, with_iban("Again", FAKE_IBAN)).await,
        |err| matches!(err, ServiceError::DuplicateIban),
        "alice duplicate",
    );
    // Bob's own copy counts for him, and the private account stays hidden.
    assert!(!visible_set(s, bob).await.contains(&alice_private));
    expect_error(
        solde_services::create_account(s, bob, with_iban("Bob again", FAKE_IBAN)).await,
        |err| matches!(err, ServiceError::DuplicateIban),
        "bob duplicate",
    );
}

/// A bank connection found an account whose IBAN is another member's private
/// account: the owner sees the claim on that account, the claimant only a
/// synthetic placeholder, and only the owner can settle it.
async fn claims_never_leak_a_private_account(store: &dyn Store) {
    let (admin, members) = household(
        store,
        &[
            ("Alice Test", "alice@example.test", Role::Member),
            ("Bob Test", "bob@example.test", Role::Member),
        ],
    )
    .await;
    let (alice, bob) = (&members[0], &members[1]);
    let carol = &admin;
    let s = store;

    let alice_account =
        solde_services::create_account(s, alice, with_iban("Alice private", FAKE_IBAN))
            .await
            .expect("alice account")
            .account
            .id;

    // The sync engine records the claim and the quarantined source; this
    // test drives the same store calls directly.
    let bob_connection = s
        .create_connection(NewConnection {
            household_id: bob.household_id(),
            owner_user_id: bob.user_id(),
            connector_id: "fake-bank".to_owned(),
            sealed_credentials: "sealed-fake-credentials".to_owned(),
            sealed_session: None,
        })
        .await
        .expect("connection");
    let claim = s
        .create_account_claim(NewAccountClaim {
            household_id: bob.household_id(),
            iban: "fr76 0000 0000 0000 0000 0000 000".to_owned(),
            requester_user_id: bob.user_id(),
            target_account_id: Some(alice_account),
        })
        .await
        .expect("claim");
    s.upsert_account_source(NewAccountSource {
        account_id: alice_account,
        connection_id: bob_connection.id,
        remote_account_id: "CHK-001".to_owned(),
        authoritative: false,
        state: SourceState::PendingClaim,
    })
    .await
    .expect("pending source");

    // Bob's placeholder carries no account details, only a masked IBAN.
    let bob_claims = solde_services::list_claims_for_requester(s, bob)
        .await
        .expect("bob claims");
    assert_eq!(bob_claims.len(), 1);
    assert_eq!(bob_claims[0].id, claim.id);
    assert_eq!(bob_claims[0].iban_masked, "**** 0000");
    assert_eq!(bob_claims[0].status, ClaimStatus::Pending);

    // Alice sees the claim on the account she owns, with the requester's name.
    let alice_claims = solde_services::list_claims_for_owner(s, alice)
        .await
        .expect("alice claims");
    assert_eq!(alice_claims.len(), 1);
    assert_eq!(alice_claims[0].claim.id, claim.id);
    assert_eq!(alice_claims[0].requester_name, "Bob Test");

    // Another member sees nothing, on either side.
    assert!(
        solde_services::list_claims_for_owner(s, carol)
            .await
            .expect("carol owner")
            .is_empty()
    );
    assert!(
        solde_services::list_claims_for_requester(s, carol)
            .await
            .expect("carol claims")
            .is_empty()
    );
    assert!(
        solde_services::list_claims_for_owner(s, bob)
            .await
            .expect("bob is not an owner")
            .is_empty()
    );

    // Only Alice may settle the claim; Bob and Carol answer NotFound.
    assert_not_found(
        solde_services::accept_claim(s, bob, claim.id, Permission::Read).await,
        "bob accept",
    );
    assert_not_found(
        solde_services::refuse_claim(s, bob, claim.id).await,
        "bob refuse",
    );
    assert_not_found(
        solde_services::accept_claim(s, carol, claim.id, Permission::Read).await,
        "carol accept",
    );

    // Accepting grants the access; the quarantined source is activated too.
    solde_services::accept_claim(s, alice, claim.id, Permission::Read)
        .await
        .expect("accept");
    assert!(visible_set(s, bob).await.contains(&alice_account));
    let bob_claims = solde_services::list_claims_for_requester(s, bob)
        .await
        .expect("bob claims");
    assert_eq!(bob_claims[0].status, ClaimStatus::Accepted);
    assert!(
        solde_services::list_transactions(s, bob, alice_account, 10)
            .await
            .expect("transactions")
            .is_empty(),
        "nothing was written before the share"
    );

    // A refusal is durable; accepting the same claim afterwards conflicts.
    let other = solde_services::create_account(
        s,
        alice,
        with_iban("Alice other", "FR76 0000 0000 0000 0000 0000 097"),
    )
    .await
    .expect("other account")
    .account
    .id;
    let refused = s
        .create_account_claim(NewAccountClaim {
            household_id: bob.household_id(),
            iban: "FR7600000000000000000000097".to_owned(),
            requester_user_id: bob.user_id(),
            target_account_id: Some(other),
        })
        .await
        .expect("second claim");
    solde_services::refuse_claim(s, alice, refused.id)
        .await
        .expect("refuse");
    expect_error(
        solde_services::accept_claim(s, alice, refused.id, Permission::Read).await,
        |err| matches!(err, ServiceError::Conflict),
        "accept a refused claim",
    );
    let listed = solde_services::list_claims_for_owner(s, alice)
        .await
        .expect("owner");
    let listed = listed
        .iter()
        .find(|claim| claim.claim.id == refused.id)
        .expect("still listed");
    assert_eq!(listed.claim.status, ClaimStatus::Refused);
    assert!(
        !visible_set(s, bob).await.contains(&other),
        "a refusal grants nothing"
    );

    // An explicit share afterwards is an agreement: it settles the refusal
    // instead of leaving a refused claim next to an active source.
    solde_services::share_account(s, alice, other, bob.user_id(), Permission::Read)
        .await
        .expect("share after refusal");
    let settled = solde_services::list_claims_for_owner(s, alice)
        .await
        .expect("owner");
    let settled = settled
        .iter()
        .find(|claim| claim.claim.id == refused.id)
        .expect("still listed");
    assert_eq!(settled.claim.status, ClaimStatus::Accepted);
    assert!(visible_set(s, bob).await.contains(&other));
}

/// How many times each race below is replayed: enough to hit the window
/// between the check and the write without the fix, still fast.
const RACE_ROUNDS: usize = 20;

/// Alice creates the same IBAN twice at once: the duplicate check and the
/// insert are one atomic step, so exactly one creation wins.
async fn concurrent_duplicate_iban(store: &dyn Store) {
    let (_, members) =
        household(store, &[("Alice Test", "alice@example.test", Role::Member)]).await;
    let alice = &members[0];
    for round in 0..RACE_ROUNDS {
        let (first, second) = tokio::join!(
            solde_services::create_account(store, alice, with_iban("First", FAKE_IBAN)),
            solde_services::create_account(store, alice, with_iban("Second", FAKE_IBAN)),
        );
        let mut created = Vec::new();
        for result in [first, second] {
            match result {
                Ok(visible) => created.push(visible.account.id),
                Err(ServiceError::DuplicateIban) => {}
                Err(err) => panic!("round {round}: unexpected error {err:?}"),
            }
        }
        assert_eq!(created.len(), 1, "round {round}: exactly one account");
        for id in created {
            solde_services::delete_account(store, alice, id)
                .await
                .expect("clean up");
        }
    }
}

/// Alice revokes Bob while Bob, a co-owner until then, re-grants himself:
/// Bob's permission is checked inside the write, so a revocation that went
/// through is never undone.
async fn concurrent_share_and_revoke(store: &dyn Store) {
    let (_, members) = household(
        store,
        &[
            ("Alice Test", "alice@example.test", Role::Member),
            ("Bob Test", "bob@example.test", Role::Member),
        ],
    )
    .await;
    let (alice, bob) = (&members[0], &members[1]);
    for round in 0..RACE_ROUNDS {
        let joint = solde_services::create_account(store, alice, account("Joint", Currency::EUR))
            .await
            .expect("joint")
            .account
            .id;
        solde_services::share_account(store, alice, joint, bob.user_id(), Permission::Owner)
            .await
            .expect("bob co-owner");
        let (revoked, regranted) = tokio::join!(
            solde_services::revoke_access(store, alice, joint, bob.user_id()),
            solde_services::share_account(store, bob, joint, bob.user_id(), Permission::Owner),
        );
        if let Err(err) = revoked {
            panic!("round {round}: revoke failed: {err:?}");
        }
        match regranted {
            Ok(()) | Err(ServiceError::NotFound) => {}
            Err(err) => panic!("round {round}: unexpected error {err:?}"),
        }
        let access = solde_services::list_account_access(store, alice, joint)
            .await
            .expect("access");
        assert!(
            access.iter().all(|grant| grant.user_id != bob.user_id()),
            "round {round}: a revoked member got their access back"
        );
        assert_not_found(
            solde_services::get_account(store, bob, joint).await,
            "bob no longer sees the account",
        );
    }
}

/// Alice revokes Bob while Bob, a co-owner until then, deletes the
/// account: one of them wins, and a revoked Bob never deletes it.
async fn concurrent_delete_and_revoke(store: &dyn Store) {
    let (_, members) = household(
        store,
        &[
            ("Alice Test", "alice@example.test", Role::Member),
            ("Bob Test", "bob@example.test", Role::Member),
        ],
    )
    .await;
    let (alice, bob) = (&members[0], &members[1]);
    for round in 0..RACE_ROUNDS {
        let joint = solde_services::create_account(store, alice, account("Joint", Currency::EUR))
            .await
            .expect("joint")
            .account
            .id;
        solde_services::share_account(store, alice, joint, bob.user_id(), Permission::Owner)
            .await
            .expect("bob co-owner");
        let (revoked, deleted) = tokio::join!(
            solde_services::revoke_access(store, alice, joint, bob.user_id()),
            solde_services::delete_account(store, bob, joint),
        );
        let exists = solde_services::get_account(store, alice, joint)
            .await
            .is_ok();
        match (revoked, deleted) {
            (Err(ServiceError::NotFound), Ok(())) => assert!(!exists, "round {round}"),
            (Ok(()), Err(ServiceError::NotFound)) => assert!(exists, "round {round}"),
            (revoked, deleted) => panic!(
                "round {round}: unexpected outcome (revoke ok: {}, delete ok: {})",
                revoked.is_ok(),
                deleted.is_ok()
            ),
        }
    }
}

/// Alice demotes Bob to a reader while Bob, a co-owner until then, edits
/// the account: one of them wins, and a demoted Bob never changes it.
async fn concurrent_update_and_demote(store: &dyn Store) {
    let (_, members) = household(
        store,
        &[
            ("Alice Test", "alice@example.test", Role::Member),
            ("Bob Test", "bob@example.test", Role::Member),
        ],
    )
    .await;
    let (alice, bob) = (&members[0], &members[1]);
    for round in 0..RACE_ROUNDS {
        let joint = solde_services::create_account(store, alice, account("Joint", Currency::EUR))
            .await
            .expect("joint")
            .account
            .id;
        solde_services::share_account(store, alice, joint, bob.user_id(), Permission::Owner)
            .await
            .expect("bob co-owner");
        let (demoted, updated) = tokio::join!(
            solde_services::share_account(store, alice, joint, bob.user_id(), Permission::Read),
            solde_services::update_account(
                store,
                bob,
                joint,
                AccountUpdate {
                    name: Some("Renamed by Bob".to_owned()),
                    balance_minor: Some(Some(1)),
                },
            ),
        );
        assert!(demoted.is_ok(), "round {round}: the demotion always lands");
        let stored = solde_services::get_account(store, alice, joint)
            .await
            .expect("alice still owns it")
            .account;
        match updated {
            Ok(_) => assert_eq!(stored.name, "Renamed by Bob", "round {round}"),
            Err(ServiceError::Forbidden) => {
                assert_eq!(stored.name, "Joint", "round {round}");
                assert_eq!(
                    stored.balance,
                    Some(Money::from_minor(10_000, Currency::EUR)),
                    "round {round}"
                );
            }
            Err(err) => panic!("round {round}: unexpected update error {err:?}"),
        }
    }
}

/// Bob, a writer, keeps adding transactions while Alice revokes him and
/// then counts them: no transaction may appear after the revocation she
/// observed.
async fn concurrent_transaction_and_revoke(store: &dyn Store) {
    let (_, members) = household(
        store,
        &[
            ("Alice Test", "alice@example.test", Role::Member),
            ("Bob Test", "bob@example.test", Role::Member),
        ],
    )
    .await;
    let (alice, bob) = (&members[0], &members[1]);
    for round in 0..RACE_ROUNDS {
        let joint = solde_services::create_account(store, alice, account("Joint", Currency::EUR))
            .await
            .expect("joint")
            .account
            .id;
        solde_services::share_account(store, alice, joint, bob.user_id(), Permission::Write)
            .await
            .expect("bob writer");
        let writes = async {
            let mut added = 0usize;
            for _ in 0..200 {
                match solde_services::create_transaction(
                    store,
                    bob,
                    joint,
                    spending(-100, "Fake shop"),
                )
                .await
                {
                    Ok(_) => added += 1,
                    Err(ServiceError::NotFound) => return added,
                    Err(err) => panic!("round {round}: unexpected error {err:?}"),
                }
            }
            panic!("round {round}: the revocation never took effect");
        };
        let revoke_then_count = async {
            tokio::task::yield_now().await;
            solde_services::revoke_access(store, alice, joint, bob.user_id())
                .await
                .expect("revoke");
            solde_services::list_transactions(store, alice, joint, 1000)
                .await
                .expect("list")
                .len()
        };
        let (added, seen) = tokio::join!(writes, revoke_then_count);
        let total = solde_services::list_transactions(store, alice, joint, 1000)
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

async fn amounts_and_ibans_are_validated(store: &dyn Store) {
    let (_, members) =
        household(store, &[("Alice Test", "alice@example.test", Role::Member)]).await;
    let alice = &members[0];
    let s = store;

    for iban in ["FR76 0000 0000 0000 0000 0000 001", "not an iban", "FR76"] {
        expect_error(
            solde_services::create_account(s, alice, with_iban("Bad", iban)).await,
            |err| matches!(err, ServiceError::Invalid(ValidationError::InvalidIban)),
            "invalid iban",
        );
    }
    // A blank IBAN is no IBAN.
    let blank = solde_services::create_account(s, alice, with_iban("Blank", "   "))
        .await
        .expect("blank iban");
    assert_eq!(blank.account.iban, None);

    for balance in [MAX_AMOUNT_MINOR + 1, -MAX_AMOUNT_MINOR - 1, i64::MIN] {
        let input = NewManualAccount {
            balance_minor: Some(balance),
            ..account("Huge", Currency::EUR)
        };
        expect_error(
            solde_services::create_account(s, alice, input).await,
            |err| {
                matches!(
                    err,
                    ServiceError::Invalid(ValidationError::AmountOutOfRange)
                )
            },
            "balance out of range",
        );
    }
    let edge = solde_services::create_account(
        s,
        alice,
        NewManualAccount {
            balance_minor: Some(-MAX_AMOUNT_MINOR),
            ..account("Edge", Currency::EUR)
        },
    )
    .await
    .expect("edge balance");
    let id = edge.account.id;
    for amount in [MAX_AMOUNT_MINOR + 1, i64::MIN] {
        expect_error(
            solde_services::create_transaction(s, alice, id, spending(amount, "Huge")).await,
            |err| {
                matches!(
                    err,
                    ServiceError::Invalid(ValidationError::AmountOutOfRange)
                )
            },
            "amount out of range",
        );
    }
    solde_services::create_transaction(s, alice, id, spending(MAX_AMOUNT_MINOR, "Edge"))
        .await
        .expect("edge amount");
}

/// The current balance is the opening balance plus booked transactions,
/// per account, and a viewer only ever gets it for accounts they see.
async fn current_balances(store: &dyn Store) {
    let (_, members) = household(
        store,
        &[
            ("Alice Test", "alice@example.test", Role::Member),
            ("Bob Test", "bob@example.test", Role::Member),
        ],
    )
    .await;
    let (alice, bob) = (&members[0], &members[1]);
    let s = store;

    let private = solde_services::create_account(s, alice, account("Alice", Currency::EUR))
        .await
        .expect("private");
    assert_eq!(private.current_balance_minor, Some(10_000), "new account");
    let private = private.account.id;
    let joint = solde_services::create_account(s, alice, account("Joint", Currency::EUR))
        .await
        .expect("joint")
        .account
        .id;
    let unknown = solde_services::create_account(
        s,
        alice,
        NewManualAccount {
            balance_minor: None,
            ..account("No opening balance", Currency::EUR)
        },
    )
    .await
    .expect("no opening");
    assert_eq!(unknown.current_balance_minor, None);
    let unknown = unknown.account.id;
    let edge = solde_services::create_account(
        s,
        alice,
        NewManualAccount {
            balance_minor: Some(MAX_AMOUNT_MINOR),
            ..account("Edge", Currency::EUR)
        },
    )
    .await
    .expect("edge")
    .account
    .id;

    for (id, minor, label) in [
        (private, -2_550, "Fake grocer"),
        (private, 100_000, "Fake salary"),
        (joint, -1_000, "Fake utility"),
        (unknown, -4_200, "Fake bakery"),
        (edge, 1, "Fake interest"),
    ] {
        solde_services::create_transaction(s, alice, id, spending(minor, label))
            .await
            .expect("booked");
    }
    // Pending transactions do not count yet.
    solde_services::create_transaction(
        s,
        alice,
        private,
        NewManualTransaction {
            status: TransactionStatus::Pending,
            ..spending(-999, "Fake pending")
        },
    )
    .await
    .expect("pending");
    solde_services::share_account(s, alice, joint, bob.user_id(), Permission::Read)
        .await
        .expect("share joint");

    let balances = |list: Vec<solde_services::VisibleAccount>| {
        list.into_iter()
            .map(|visible| (visible.account.id, visible.current_balance_minor))
            .collect::<BTreeMap<_, _>>()
    };
    let for_alice = balances(solde_services::list_accounts(s, alice).await.expect("list"));
    assert_eq!(
        for_alice,
        BTreeMap::from([
            (private, Some(107_450)),
            (joint, Some(9_000)),
            (unknown, None),
            (edge, None),
        ]),
        "opening + booked; none without an opening balance or out of range"
    );
    for (id, expected) in &for_alice {
        let one = solde_services::get_account(s, alice, *id)
            .await
            .expect("get");
        assert_eq!(one.current_balance_minor, *expected, "get matches list");
    }

    // Bob sees the joint account's balance, and nothing about the others.
    let for_bob = balances(solde_services::list_accounts(s, bob).await.expect("bob"));
    assert_eq!(for_bob, BTreeMap::from([(joint, Some(9_000))]));
    for hidden in [private, unknown, edge] {
        assert_not_found(
            solde_services::get_account(s, bob, hidden).await,
            "hidden balance",
        );
    }

    // Back in range once the total returns within ±(2^53 − 1).
    solde_services::create_transaction(s, alice, edge, spending(-1, "Fake fee"))
        .await
        .expect("fee");
    assert_eq!(
        solde_services::get_account(s, alice, edge)
            .await
            .expect("edge")
            .current_balance_minor,
        Some(MAX_AMOUNT_MINOR)
    );
}

// --- Property: random households never leak ---------------------------

/// Tiny deterministic PRNG (xorshift64*), as in `core-domain`.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0 | 1;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, bound: u64) -> usize {
        usize::try_from(self.next() % bound).expect("small bound")
    }
}

const HOUSEHOLDS: u64 = 256;
const PERMISSIONS: [Permission; 3] = [Permission::Read, Permission::Write, Permission::Owner];

/// Builds random households through the use cases, keeping an independent
/// model of who was granted what, then checks every viewer against it: no
/// list ever returns an entity outside `visible_account_ids`, which matches
/// the model exactly, and invisible accounts answer `NotFound`.
async fn random_households(db: Db) {
    // How often each branch ran: [invisible, read-only, writable].
    let mut seen = [0_u32; 3];
    let Some(mut handle) = TestDb::open(db).await else {
        return;
    };
    for case in 0..HOUSEHOLDS {
        if case > 0 {
            handle = handle.reset().await;
        }
        one_household(&*handle.store, case, &mut seen).await;
    }
    handle.close().await;
    assert!(seen.iter().all(|&count| count > 0), "weak sweep: {seen:?}");
}

async fn one_household(store: &dyn Store, case: u64, seen: &mut [u32; 3]) {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15 ^ case.wrapping_mul(0xD1B5_4A32_D192_ED03));
    let member_count = 1 + rng.below(4);
    let specs: Vec<(String, String, Role)> = (0..member_count)
        .map(|i| {
            let role = if rng.below(3) == 0 {
                Role::Admin
            } else {
                Role::Member
            };
            (
                format!("Member {i}"),
                format!("member{i}@example.test"),
                role,
            )
        })
        .collect();
    let borrowed: Vec<(&str, &str, Role)> = specs
        .iter()
        .map(|(name, email, role)| (name.as_str(), email.as_str(), *role))
        .collect();
    let (admin, mut viewers) = household(store, &borrowed).await;
    viewers.push(admin);

    // Model: (account, user) -> permission.
    let mut model: BTreeMap<(AccountId, UserId), Permission> = BTreeMap::new();
    let mut accounts = Vec::new();
    for i in 0..rng.below(6) {
        let owner = &viewers[rng.below(viewers.len() as u64)];
        let id = solde_services::create_account(
            store,
            owner,
            account(&format!("Account {i}"), Currency::EUR),
        )
        .await
        .expect("create account")
        .account
        .id;
        model.insert((id, owner.user_id()), Permission::Owner);
        solde_services::create_transaction(store, owner, id, spending(-100, "Seed"))
            .await
            .expect("seed transaction");
        accounts.push((id, owner.user_id()));
    }
    for &(id, owner_id) in &accounts {
        let owner = viewers
            .iter()
            .find(|viewer| viewer.user_id() == owner_id)
            .expect("owner viewer");
        for other in &viewers {
            if other.user_id() == owner_id || rng.below(2) == 0 {
                continue;
            }
            let permission = PERMISSIONS[rng.below(3)];
            solde_services::share_account(store, owner, id, other.user_id(), permission)
                .await
                .expect("share");
            model.insert((id, other.user_id()), permission);
            if rng.below(4) == 0 {
                solde_services::revoke_access(store, owner, id, other.user_id())
                    .await
                    .expect("revoke");
                model.remove(&(id, other.user_id()));
            }
        }
    }

    let ghost = AccountId::from_u128(uuid::Uuid::now_v7().as_u128());
    for viewer in &viewers {
        let expected: BTreeMap<AccountId, Permission> = model
            .iter()
            .filter(|((_, user), _)| *user == viewer.user_id())
            .map(|(&(account, _), &permission)| (account, permission))
            .collect();
        let visible = solde_services::visible_account_ids(store, viewer)
            .await
            .expect("visible");
        assert_eq!(
            visible, expected,
            "case {case}: visibility differs from grants"
        );

        let listed = solde_services::list_accounts(store, viewer)
            .await
            .expect("list");
        for item in &listed {
            assert_eq!(
                visible.get(&item.account.id),
                Some(&item.permission),
                "case {case}: listed an invisible account"
            );
        }
        assert_eq!(listed.len(), visible.len(), "case {case}: missing account");

        for &(id, _) in &accounts {
            let permission = visible.get(&id).copied();
            let got = solde_services::get_account(store, viewer, id).await;
            let transactions = solde_services::list_transactions(store, viewer, id, 100).await;
            let write =
                solde_services::create_transaction(store, viewer, id, spending(-1, "Probe")).await;
            match permission {
                None => {
                    seen[0] += 1;
                    assert_not_found(got, "invisible get");
                    assert_not_found(transactions, "invisible transactions");
                    assert_not_found(write, "invisible write");
                }
                Some(permission) => {
                    assert_eq!(got.expect("visible get").permission, permission);
                    let transactions = transactions.expect("visible transactions");
                    assert!(transactions.iter().all(|t| t.account_id == id));
                    if permission == Permission::Read {
                        seen[1] += 1;
                        assert_forbidden(write, "read-only write");
                    } else {
                        seen[2] += 1;
                        write.expect("write allowed");
                    }
                }
            }
        }
        assert_not_found(
            solde_services::get_account(store, viewer, ghost).await,
            "ghost",
        );
    }
}

#[tokio::test]
async fn random_households_sqlite() {
    random_households(Db::SqliteMemory).await;
}

#[tokio::test]
async fn random_households_postgres() {
    random_households(Db::Postgres).await;
}

/// Budgets are personal and aggregate only what the member may see. A shared
/// account feeds each of its members; a private account feeds only its owner.
async fn budgets_are_personal_and_use_visible_accounts(store: &dyn Store) {
    let (admin, members) = household(
        store,
        &[
            ("Alice Test", "alice@example.test", Role::Member),
            ("Bob Test", "bob@example.test", Role::Member),
        ],
    )
    .await;
    let (alice, bob) = (members[0], members[1]);

    let joint = solde_services::create_account(store, &alice, account("Joint", Currency::EUR))
        .await
        .expect("joint account")
        .account;
    solde_services::share_account(store, &alice, joint.id, bob.user_id(), Permission::Read)
        .await
        .expect("share joint");
    let private = solde_services::create_account(store, &alice, account("Private", Currency::EUR))
        .await
        .expect("private account")
        .account;
    let courses = solde_services::create_household_category(
        store,
        &admin,
        NewCategoryInput {
            name: "Courses".to_owned(),
            kind: CategoryKind::Expense,
            color: ColorChoice::Palette(CategoryColor::Pine),
        },
    )
    .await
    .expect("household category");
    let income = solde_services::create_household_category(
        store,
        &admin,
        NewCategoryInput {
            name: "Salary".to_owned(),
            kind: CategoryKind::Income,
            color: ColorChoice::Palette(CategoryColor::Pine),
        },
    )
    .await
    .expect("income category");
    for (account_id, minor) in [(joint.id, -1_000), (private.id, -500)] {
        solde_services::create_transaction(
            store,
            &alice,
            account_id,
            NewManualTransaction {
                booking_date: Date::from_ymd(2026, 10, 5).expect("valid date"),
                category: Some(courses.id),
                ..spending(minor, "Fake grocer")
            },
        )
        .await
        .expect("transaction");
    }

    let alice_budget = solde_services::create_budget(
        store,
        &alice,
        NewBudgetInput {
            category_id: courses.id,
            currency: None,
            limit_minor: 40_000,
            year: 2026,
            month: 10,
        },
    )
    .await
    .expect("alice budget");
    assert_eq!(alice_budget.budget.currency(), Currency::EUR, "EUR default");
    assert_eq!(alice_budget.spent.amount_minor(), 1_500);

    // A second member starts with no budget at all.
    assert!(
        solde_services::list_budgets(store, &bob, 2026, 10)
            .await
            .expect("bob budgets")
            .is_empty()
    );
    let bob_budget = solde_services::create_budget(
        store,
        &bob,
        NewBudgetInput {
            category_id: courses.id,
            currency: Some(Currency::EUR),
            limit_minor: 40_000,
            year: 2026,
            month: 10,
        },
    )
    .await
    .expect("bob budget");
    assert_eq!(
        bob_budget.spent.amount_minor(),
        1_000,
        "the shared account counts, Alice's private one never does"
    );
    let bob_rows = solde_services::list_budget_transactions(
        store,
        &bob,
        bob_budget.budget.id,
        2026,
        10,
        None,
        100,
    )
    .await
    .expect("bob budget rows");
    assert_eq!(bob_rows.transactions.len(), 1);
    assert_eq!(
        bob_rows.transactions[0].amount.amount_minor(),
        -1_000,
        "never Alice's private transaction"
    );
    let alice_rows = solde_services::list_budget_transactions(
        store,
        &alice,
        alice_budget.budget.id,
        2026,
        10,
        None,
        100,
    )
    .await
    .expect("alice budget rows");
    assert_eq!(alice_rows.transactions.len(), 2);
    assert_not_found(
        solde_services::list_budget_transactions(
            store,
            &bob,
            alice_budget.budget.id,
            2026,
            10,
            None,
            100,
        )
        .await,
        "another member's budget transactions",
    );

    assert_eq!(
        solde_services::list_budgets(store, &alice, 2026, 10)
            .await
            .expect("alice list")
            .len(),
        1,
        "budgets are personal"
    );
    assert_eq!(
        solde_services::list_budgets(store, &alice, 2026, 11)
            .await
            .expect("next month")
            .len(),
        1,
        "a budget recurs every month"
    );
    assert_not_found(
        solde_services::update_budget(store, &bob, alice_budget.budget.id, 1, 2026, 10).await,
        "another member's budget",
    );
    assert_not_found(
        solde_services::delete_budget(store, &bob, alice_budget.budget.id).await,
        "another member's budget",
    );
    assert_eq!(
        solde_services::update_budget(store, &alice, alice_budget.budget.id, 50_000, 2026, 10)
            .await
            .expect("own budget")
            .budget
            .limit
            .amount_minor(),
        50_000
    );

    expect_error(
        solde_services::create_budget(
            store,
            &alice,
            NewBudgetInput {
                category_id: courses.id,
                currency: None,
                limit_minor: 1,
                year: 2026,
                month: 10,
            },
        )
        .await,
        |err| matches!(err, ServiceError::Conflict),
        "duplicate budget",
    );
    expect_error(
        solde_services::create_budget(
            store,
            &alice,
            NewBudgetInput {
                category_id: income.id,
                currency: None,
                limit_minor: 1,
                year: 2026,
                month: 10,
            },
        )
        .await,
        |err| {
            matches!(
                err,
                ServiceError::Invalid(ValidationError::NotAnExpenseCategory)
            )
        },
        "income category",
    );
    expect_error(
        solde_services::create_budget(
            store,
            &bob,
            NewBudgetInput {
                category_id: courses.id,
                currency: None,
                limit_minor: 1,
                year: 2026,
                month: 13,
            },
        )
        .await,
        |err| {
            matches!(
                err,
                ServiceError::Invalid(ValidationError::InvalidBudgetPeriod)
            )
        },
        "invalid month",
    );
    solde_services::delete_budget(store, &bob, bob_budget.budget.id)
        .await
        .expect("delete own");
}
