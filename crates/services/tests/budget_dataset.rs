// SPDX-License-Identifier: AGPL-3.0-or-later
//! End-to-end budget scenario on the committed Fake Bank dataset:
//! 60 October 2026 transactions, a rule mapping `CARREFOUR` to one category,
//! and a 400 EUR monthly budget. The consumed amount must be exact to the
//! minor unit.
//!
//! The dataset is fictional (see `crates/services/tests/data/`).

use std::str::FromStr as _;
use std::sync::Arc;

use serde::Deserialize;
use solde_core_domain::{
    AccountKind, CategoryKind, Currency, Date, Money, Role, RuleMatch, RuleScope, Transaction,
    TransactionStatus,
};
use solde_services::{
    ColorChoice, NewBudgetInput, NewCategoryInput, NewManualAccount, NewMemberInput, Store, Viewer,
    create_account, create_budget, create_household_category, list_budgets,
};
use solde_storage::{NewCategorizationRule, NewTransaction, SqlStore};

const DATASET: &str = include_str!("data/budget-2026-10.json");

#[derive(Deserialize)]
struct Dataset {
    month: String,
    currency: String,
    label_rule: String,
    category: DatasetCategory,
    budget_limit_minor: i64,
    transactions: Vec<DatasetTransaction>,
}

#[derive(Deserialize)]
struct DatasetCategory {
    name: String,
    kind: String,
}

#[derive(Deserialize)]
struct DatasetTransaction {
    booking_date: String,
    amount_minor: i64,
    label: String,
    status: String,
}

fn dataset() -> Dataset {
    serde_json::from_str(DATASET).expect("valid embedded dataset")
}

fn period(dataset: &Dataset) -> (i32, u8) {
    let mut parts = dataset.month.split('-');
    let year = parts.next().expect("year").parse().expect("numeric year");
    let month = parts.next().expect("month").parse().expect("numeric month");
    (year, month)
}

#[tokio::test]
async fn carrefour_budget_is_exact_to_the_minor_unit() {
    let dataset = dataset();
    assert_eq!(
        dataset.transactions.len(),
        60,
        "the scenario needs 60 transactions"
    );
    let store: Arc<dyn Store> =
        Arc::new(SqlStore::open_sqlite_memory().await.expect("open memory"));
    let (_, admin) = solde_services::bootstrap(
        &*store,
        "Test home",
        NewMemberInput {
            name: "Alice Test".to_owned(),
            email: "alice@example.test".to_owned(),
            password_hash: "$argon2id$v=19$m=19456,t=2,p=1$ZmFrZXNhbHQ$ZmFrZWhhc2hmb3J0ZXN0cw"
                .to_owned(),
        },
    )
    .await
    .expect("bootstrap");
    let viewer = Viewer::load(&*store, admin.id).await.expect("viewer");
    assert_eq!(viewer.role(), Role::Admin);

    let currency = Currency::new(&dataset.currency).expect("dataset currency is ISO 4217");
    let account = create_account(
        &*store,
        &viewer,
        NewManualAccount {
            kind: AccountKind::Checking,
            name: "Joint current account".to_owned(),
            iban: None,
            currency,
            balance_minor: None,
        },
    )
    .await
    .expect("account");
    let kind = match dataset.category.kind.as_str() {
        "expense" => CategoryKind::Expense,
        "income" => CategoryKind::Income,
        other => panic!("unknown category kind {other}"),
    };
    let category = create_household_category(
        &*store,
        &viewer,
        NewCategoryInput {
            name: dataset.category.name.clone(),
            kind,
            color: ColorChoice::Palette(solde_core_domain::CategoryColor::Pine),
        },
    )
    .await
    .expect("category");

    for entry in &dataset.transactions {
        store
            .create_transaction(
                viewer.user_id(),
                NewTransaction {
                    account_id: account.account.id,
                    booking_date: Date::from_str(&entry.booking_date).expect("date"),
                    value_date: None,
                    amount: Money::from_minor(entry.amount_minor, currency),
                    label: entry.label.clone(),
                    status: if entry.status == "pending" {
                        TransactionStatus::Pending
                    } else {
                        TransactionStatus::Booked
                    },
                    category: None,
                },
            )
            .await
            .expect("transaction");
    }
    let rule = store
        .create_rule(NewCategorizationRule {
            household_id: viewer.household_id(),
            scope: RuleScope::Personal(viewer.user_id()),
            category: category.id,
            terms: vec![dataset.label_rule.to_lowercase()],
            match_mode: RuleMatch::Any,
            priority: 0,
        })
        .await
        .expect("rule");
    let candidates = store
        .list_uncategorized_transactions(account.account.id, 1000)
        .await
        .expect("candidates");
    let ids: Vec<_> = candidates
        .iter()
        .map(|transaction| transaction.id)
        .collect();
    let updated = store
        .apply_rule(viewer.user_id(), rule.id, &ids)
        .await
        .expect("apply rule");
    assert_eq!(updated, 8, "only the CARREFOUR labels match");

    let (year, month) = period(&dataset);
    let budget = create_budget(
        &*store,
        &viewer,
        NewBudgetInput {
            category_id: category.id,
            currency: None,
            limit_minor: dataset.budget_limit_minor,
            year,
            month,
        },
    )
    .await
    .expect("budget");
    assert_eq!(budget.budget.currency(), Currency::EUR, "EUR by default");
    assert_eq!(budget.budget.limit.amount_minor(), 40_000);
    assert_eq!(
        budget.spent.amount_minor(),
        39_029,
        "the 8 CARREFOUR debits, exact to the cent"
    );

    let listed = list_budgets(&*store, &viewer, year, month)
        .await
        .expect("list");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].spent.amount_minor(), 39_029);
    assert_eq!(listed[0].category.id, category.id);

    let all: Vec<Transaction> = store
        .list_transactions(account.account.id, 1000)
        .await
        .expect("transactions");
    let categorized = all
        .iter()
        .filter(|transaction| transaction.category == Some(category.id))
        .count();
    assert_eq!(categorized, 8);
}
