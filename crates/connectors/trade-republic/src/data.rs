// SPDX-License-Identifier: AGPL-3.0-or-later
//! Reads Trade Republic's payloads into the SDK's DTOs.
//!
//! Every field name here is an observation from the S1 spike and pytr, not a
//! documented contract: each reader is defensive and skips what it cannot
//! classify rather than guessing. Text coming from the bank is untrusted and
//! is only ever copied into a label or a name.

use serde_json::Value;
use solde_connector_sdk::{
    Currency, DateTime, Quantity, RemotePosition, RemoteTransaction, TransactionStatus, Utc,
};

use crate::protocol::parse_instant;

/// Event types the S1 spike measured as cash movements on a real account.
/// Trade Republic uses UPPER_SNAKE names. An unlisted type is skipped rather
/// than guessed: add it when a sync observes it.
const CASH_EVENT_TYPES: &[&str] = &[
    // Measured (S1, § 4.3).
    "BANK_TRANSACTION_INCOMING",
    "BANK_TRANSACTION_OUTGOING",
    "CARD_TRANSACTION",
    "PEA_SAVINGS_PLAN_PAY_IN",
    "TRADING_SAVINGSPLAN_EXECUTED",
    "SAVEBACK_AGGREGATE",
    // Likely cash movements, to confirm: dividends, interest, taxes and fees.
    "DIVIDEND",
    "INTEREST_PAYMENT",
    "TAX",
    "TAX_REFUND",
    "FEE",
];

/// One account pair: a securities account and its product.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountPair {
    pub securities: String,
    /// The cash pocket's own account number, when the bank gives one.
    pub cash: Option<String>,
    /// `DEFAULT`, `TAX_WRAPPER`, `CRYPTO`, `PRIVATE_EQUITY`, …
    pub product: String,
}

/// The securities accounts of an `accountPairs` answer, deduplicated.
pub fn account_pairs(answer: &Value) -> Vec<AccountPair> {
    let mut seen = std::collections::BTreeSet::new();
    answer
        .get("accounts")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let map = item.as_object()?;
                    let securities = map
                        .get("securitiesAccountNumber")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|number| !number.is_empty())?
                        .to_owned();
                    if !seen.insert(securities.clone()) {
                        return None;
                    }
                    let product = map
                        .get("productType")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned();
                    let cash = map
                        .get("cashAccountNumber")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|number| !number.is_empty())
                        .map(str::to_owned);
                    Some(AccountPair {
                        securities,
                        cash,
                        product,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The cash pocket's account number, chosen independently of the bank's pair
/// order: the ordinary (`DEFAULT`) product first, then the smallest number.
/// A reordered answer must never rename the account (and re-ingest its
/// timeline into a second one).
pub fn cash_account_number(pairs: &[AccountPair]) -> Option<String> {
    pairs
        .iter()
        .filter_map(|pair| {
            pair.cash
                .as_deref()
                .map(|cash| (cash, pair.product.as_str()))
        })
        .min_by(|(left_cash, left_product), (right_cash, right_product)| {
            let left_default = *left_product == "DEFAULT";
            let right_default = *right_product == "DEFAULT";
            right_default
                .cmp(&left_default)
                .then_with(|| left_cash.cmp(right_cash))
        })
        .map(|(cash, _)| cash.to_owned())
}

/// A readable account name from Trade Republic's product type. `TAX_WRAPPER`
/// is the French PEA; the security of the label matters less than being able
/// to tell the accounts apart, and the owner can rename one.
pub fn product_name(product: &str) -> String {
    match product {
        "TAX_WRAPPER" => "TR PEA".to_owned(),
        "DEFAULT" | "" => "TR Titres".to_owned(),
        "CRYPTO" => "TR Crypto".to_owned(),
        "PRIVATE_EQUITY" => "TR Private Equity".to_owned(),
        other => {
            let cleaned: String = other
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
                .take(32)
                .collect();
            if cleaned.is_empty() {
                "TR Titres".to_owned()
            } else {
                format!("TR {cleaned}")
            }
        }
    }
}

/// The venue to price an instrument on: LSX whenever listed, else the first
/// listed one, else LSX (the spike's measured default). A venue is a string,
/// or an object naming it (`slug`/`id`).
pub fn ticker_exchange(instrument: &Value) -> String {
    const DEFAULT: &str = "LSX";
    let Some(ids) = instrument.get("exchangeIds").and_then(Value::as_array) else {
        return DEFAULT.to_owned();
    };
    let mut first = None;
    for id in ids {
        let exchange = match id {
            Value::String(text) => Some(text.trim()),
            Value::Object(map) => map
                .get("slug")
                .or_else(|| map.get("id"))
                .and_then(Value::as_str)
                .map(str::trim),
            _ => None,
        }
        .filter(|id| !id.is_empty());
        let Some(exchange) = exchange else {
            continue;
        };
        if exchange == DEFAULT {
            return DEFAULT.to_owned();
        }
        if first.is_none() {
            first = Some(exchange.to_owned());
        }
    }
    first.unwrap_or_else(|| DEFAULT.to_owned())
}

/// The cash balance in the `cash` topic's answer, in minor units of EUR.
///
/// Measured by the S1 spike as "a scalar or a list"; a later client documents
/// a list of `{currencyId, amount, …}` objects. Every plausible shape is
/// accepted (the first EUR entry wins). An unrecognised shape returns `None`:
/// the balance stays unknown rather than wrong.
pub fn cash_minor(answer: &Value) -> Option<i64> {
    match answer {
        Value::Number(_) | Value::String(_) => minor(answer, Currency::EUR),
        Value::Object(map) => cash_amount(map),
        Value::Array(items) => items.iter().find_map(|item| match item {
            Value::Object(map) => cash_amount(map),
            other => minor(other, Currency::EUR),
        }),
        _ => None,
    }
}

/// An amount field of a cash object, when it is in euros (the only currency
/// the accounts are opened in).
fn cash_amount(map: &serde_json::Map<String, Value>) -> Option<i64> {
    let code = map
        .get("currencyId")
        .or_else(|| map.get("currency"))
        .and_then(Value::as_str);
    if let Some(code) = code
        && !code.eq_ignore_ascii_case("EUR")
    {
        return None;
    }
    ["amount", "balance", "value", "cash", "available"]
        .iter()
        .find_map(|key| map.get(*key).and_then(|value| minor(value, Currency::EUR)))
}

/// The holdings of a `portfolio` or `compactPortfolioByType` answer, in the
/// bank's order. `None` when the answer is not a portfolio at all: reporting
/// an unknown shape as "no holdings" would wipe the account's snapshot.
pub fn positions(answer: &Value) -> Option<Vec<RemotePosition>> {
    if !is_portfolio(answer) {
        return None;
    }
    let mut out = Vec::new();
    collect_positions(answer, &mut out);
    Some(out)
}

/// A portfolio is the holdings themselves or an object carrying them under
/// `categories` (the compact topic) or `positions`.
fn is_portfolio(value: &Value) -> bool {
    match value {
        Value::Array(_) => true,
        Value::Object(map) => ["categories", "positions"]
            .iter()
            .any(|key| matches!(map.get(*key), Some(Value::Array(_)))),
        _ => false,
    }
}

fn collect_positions(value: &Value, out: &mut Vec<RemotePosition>) {
    match value {
        Value::Array(items) => {
            for item in items {
                collect_positions(item, out);
            }
        }
        Value::Object(map) => {
            if let Some(position) = position_from(map) {
                // A position object owns what it contains: do not walk into it.
                out.push(position);
                return;
            }
            for child in map.values() {
                collect_positions(child, out);
            }
        }
        _ => {}
    }
}

fn position_from(map: &serde_json::Map<String, Value>) -> Option<RemotePosition> {
    // Only an object naming an instrument and a size is a holding.
    let has_instrument =
        map.contains_key("isin") || map.contains_key("instrumentId") || map.contains_key("name");
    if !has_instrument {
        return None;
    }
    let quantity = map
        .get("quantity")
        .or_else(|| map.get("netSize"))
        .or_else(|| map.get("shares"))?;
    if tracing::enabled!(tracing::Level::DEBUG) {
        // Field names and JSON types only, never a value, and only for an
        // object that really is a position: a payload keyed by id must not
        // leak its keys.
        let mut keys: Vec<&str> = map.keys().map(String::as_str).collect();
        keys.sort_unstable();
        let cost_type = map.get("averageBuyIn").map(value_kind).unwrap_or("missing");
        tracing::debug!(keys = ?keys, cost_type, "trade republic position fields");
    }
    let quantity_text = decimal_text(quantity)?;
    let quantity: Quantity = quantity_text.parse().ok()?;
    let currency = payload_currency(map).unwrap_or(Currency::EUR);
    let isin = isin_of(map);
    let name = ["name", "instrumentName", "shortName"]
        .iter()
        .find_map(|key| map.get(*key).and_then(Value::as_str))
        .unwrap_or_default()
        .to_owned();
    let unit_price = map
        .get("price")
        .or_else(|| map.get("lastPrice"))
        .or_else(|| map.get("unitPrice"))
        .and_then(quantity_of);
    let unit_cost = map
        .get("averageBuyIn")
        .or_else(|| map.get("averageBuyInPrice"))
        .and_then(quantity_of);
    let market_value_minor = map
        .get("value")
        .or_else(|| map.get("marketValue"))
        .and_then(|value| minor(value, currency));
    Some(
        RemotePosition::new(name, quantity, currency)
            .with_isin(isin)
            .with_unit_price(unit_price)
            .with_unit_cost(unit_cost)
            .with_market_value_minor(market_value_minor),
    )
}

/// One page of `timelineTransactions`, with unusable rows skipped. A booking
/// date is the day the bank shows, in its own time zone.
pub fn transactions(answer: &Value, clock: &solde_connector_sdk::Clock) -> Vec<RemoteTransaction> {
    let items = match answer {
        Value::Array(items) => items.as_slice(),
        Value::Object(map) => match map.get("items").or_else(|| map.get("transactions")) {
            Some(Value::Array(items)) => items.as_slice(),
            _ => return Vec::new(),
        },
        _ => return Vec::new(),
    };
    items
        .iter()
        .filter_map(|item| transaction_from(item, clock))
        .collect()
}

fn transaction_from(item: &Value, clock: &solde_connector_sdk::Clock) -> Option<RemoteTransaction> {
    let map = item.as_object()?;
    // A deleted or hidden event is not part of the statement.
    if map.get("deleted").and_then(Value::as_bool) == Some(true)
        || map.get("hidden").and_then(Value::as_bool) == Some(true)
    {
        return None;
    }
    let event_type = map.get("eventType").and_then(Value::as_str)?;
    if !CASH_EVENT_TYPES
        .iter()
        .any(|known| known.eq_ignore_ascii_case(event_type))
    {
        // An unknown event type (or a position change) is not a cash
        // movement: skip it rather than guess its sign.
        return None;
    }
    let amount = map.get("amount")?;
    let (amount_text, nested_currency) = match amount {
        Value::Object(inner) => (
            decimal_text(inner.get("value").or_else(|| inner.get("amount"))?)?,
            inner.get("currency").and_then(Value::as_str),
        ),
        other => (decimal_text(other)?, None),
    };
    let currency = nested_currency
        .and_then(|code| Currency::new(code).ok())
        .or_else(|| payload_currency(map))
        .unwrap_or(Currency::EUR);
    let amount_minor = currency.parse_minor(&amount_text)?;
    let observed = ["timestamp", "date", "createdAt"]
        .iter()
        .find_map(|key| map.get(*key))
        .and_then(parse_instant)?;
    let booking_date = clock.date_of(observed);
    let status = match map.get("status").and_then(Value::as_str) {
        Some(status) => match status.to_ascii_lowercase().as_str() {
            "pending" => TransactionStatus::Pending,
            "executed" | "settled" | "booked" | "completed" | "confirmed" => {
                TransactionStatus::Booked
            }
            // Cancelled, failed or unknown: not a movement that happened.
            // Guessing `Booked` would put money in the ledger that never moved.
            _ => {
                tracing::debug!("trade republic transaction with an unrecognised status skipped");
                return None;
            }
        },
        None if map.get("pending").and_then(Value::as_bool) == Some(true) => {
            TransactionStatus::Pending
        }
        None => TransactionStatus::Booked,
    };
    let mut label = String::new();
    for key in ["title", "subtitle"] {
        if let Some(part) = map.get(key).and_then(Value::as_str) {
            if !label.is_empty() {
                label.push(' ');
            }
            label.push_str(part.trim());
        }
    }
    if label.trim().is_empty() {
        label.push_str(event_type);
    }
    let remote_id = ["id", "remoteId"]
        .iter()
        .find_map(|key| match map.get(*key) {
            Some(Value::String(text)) => Some(text.clone()),
            Some(Value::Number(number)) => Some(number.to_string()),
            _ => None,
        });
    Some(
        RemoteTransaction::new(booking_date, amount_minor, currency, label, status)
            .with_remote_id(remote_id),
    )
}

/// The `cursors.after` value of a timeline page, or the last item's id.
pub fn next_cursor(answer: &Value) -> Option<String> {
    let map = answer.as_object()?;
    // An explicit `cursors` object is authoritative: a null `after` means the
    // bank has no more pages.
    if let Some(cursors) = map.get("cursors") {
        return cursors
            .get("after")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|after| !after.is_empty())
            .map(str::to_owned);
    }
    let items = map.get("items")?.as_array()?;
    items
        .last()
        .and_then(|item| item.get("id"))
        .and_then(|id| match id {
            Value::String(text) => Some(text.clone()),
            Value::Number(number) => Some(number.to_string()),
            _ => None,
        })
}

/// The last price of a `ticker` answer, with its currency and the instant the
/// bank gives.
///
/// The measured ticker nests the price in objects (`ask`, `bid`, `last`,
/// `open`, `pre`); the key inside `last` was not pinned down by the spike, so
/// the likely names are tried before giving up.
pub fn quote(answer: &Value) -> Option<(Quantity, Currency, Option<DateTime<Utc>>)> {
    let map = answer.as_object()?;
    let last = map.get("last");
    let price = last
        .and_then(nested_price)
        .or_else(|| map.get("price"))
        .or_else(|| last.filter(|value| !value.is_object()))?;
    let currency = payload_currency(map).unwrap_or(Currency::EUR);
    let price = quantity_of(price)?;
    let quoted_at = last
        .and_then(|last| last.get("timestamp"))
        .and_then(parse_instant);
    Some((price, currency, quoted_at))
}

/// The numeric price inside a `last` object: `price`, `value` or the object's
/// own `last` field.
fn nested_price(value: &Value) -> Option<&Value> {
    let map = value.as_object()?;
    ["price", "value", "last"]
        .iter()
        .find_map(|key| map.get(*key))
        .filter(|value| !value.is_object())
}

/// The instrument's ISIN: the explicit `isin` field, or `instrumentId` when
/// it is shaped like one (the flat portfolio uses that field for the ISIN).
fn isin_of(map: &serde_json::Map<String, Value>) -> Option<String> {
    if let Some(isin) = map
        .get("isin")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|isin| !isin.is_empty())
    {
        return Some(isin.to_owned());
    }
    let candidate = map.get("instrumentId").and_then(Value::as_str)?.trim();
    is_isin(candidate).then(|| candidate.to_owned())
}

/// Twelve alphanumeric characters, the first two letters: an ISIN, not some
/// internal id.
fn is_isin(text: &str) -> bool {
    text.len() == 12
        && text.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
        && text.chars().all(|c| c.is_ascii_alphanumeric())
        && text.chars().take(2).all(|c| c.is_ascii_alphabetic())
}

/// A JSON value's type, for a structural log: never its content.
fn value_kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// A JSON number or a decimal string as exact text: never through a float.
fn decimal_text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.trim().to_owned()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

/// A decimal price kept exact, from a plain value or an object carrying
/// `value`/`amount` (the shapes Trade Republic uses).
fn quantity_of(value: &Value) -> Option<Quantity> {
    let text = match value {
        Value::Object(map) => map
            .get("value")
            .or_else(|| map.get("amount"))
            .and_then(decimal_text)?,
        other => decimal_text(other)?,
    };
    text.parse().ok()
}

fn minor(value: &Value, currency: Currency) -> Option<i64> {
    let text = decimal_text(value)?;
    currency.parse_minor(&text)
}

fn payload_currency(map: &serde_json::Map<String, Value>) -> Option<Currency> {
    map.get("currency")
        .and_then(Value::as_str)
        .and_then(|code| Currency::new(code).ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn positions_are_found_in_categories_and_keep_their_order() {
        let answer = json!({
            "categories": [
                {
                    "positions": [
                        {
                            "isin": "XX0000000001",
                            "name": "EXAMPLE WORLD INDEX FUND",
                            "quantity": "12.5",
                            "price": "98.40",
                            "averageBuyIn": "97.1234",
                            "value": "1230.00",
                            "currency": "EUR"
                        },
                        {
                            "instrumentId": "XX0000000002",
                            "name": "EXAMPLE BOND FUND",
                            "quantity": 10,
                            "price": 123.81
                        }
                    ]
                }
            ]
        });
        let positions = positions(&answer).expect("a recognised portfolio");
        assert_eq!(positions.len(), 2);
        assert_eq!(positions[0].quantity.to_string(), "12.5");
        assert_eq!(
            positions[0].unit_price.map(|price| price.to_string()),
            Some("98.4".to_owned())
        );
        assert_eq!(
            positions[0].unit_cost.map(|cost| cost.to_string()),
            Some("97.1234".to_owned()),
            "a price with more decimals than the currency is kept exact"
        );
        assert_eq!(positions[0].market_value_minor, Some(123_000));
        assert_eq!(positions[0].isin.as_deref(), Some("XX0000000001"));
        assert_eq!(positions[1].quantity.to_string(), "10");
        assert_eq!(positions[1].currency, Currency::EUR, "EUR by default");
    }

    #[test]
    fn an_empty_portfolio_is_recognised_but_an_unknown_shape_is_not() {
        // Sold out: the bank still answers with the container.
        assert_eq!(positions(&json!({ "categories": [] })), Some(Vec::new()));
        assert_eq!(positions(&json!([])), Some(Vec::new()));
        // No array at all: not a portfolio, so nothing may be wiped.
        assert_eq!(positions(&json!({})), None);
        assert_eq!(positions(&json!({ "positions": {} })), None);
        assert_eq!(positions(&json!({ "other": [] })), None);
        assert_eq!(positions(&json!(null)), None);
    }

    #[test]
    fn a_cancelled_or_unknown_status_is_not_a_movement() {
        let answer = json!([
            { "id": "1", "eventType": "DIVIDEND", "timestamp": "2026-01-14T10:00:00Z", "amount": "1.00", "status": "CANCELED" },
            { "id": "2", "eventType": "DIVIDEND", "timestamp": "2026-01-14T10:00:00Z", "amount": "1.00", "status": "SOMETHING_NEW" },
            { "id": "3", "eventType": "DIVIDEND", "timestamp": "2026-01-14T10:00:00Z", "amount": "1.00", "status": "EXECUTED" },
            { "id": "4", "eventType": "DIVIDEND", "timestamp": "2026-01-14T10:00:00Z", "amount": "1.00", "status": "PENDING" }
        ]);
        let clock = solde_connector_sdk::Clock::fixed(
            solde_connector_sdk::NaiveDate::from_ymd_opt(2026, 1, 15).expect("valid date"),
        );
        let rows = transactions(&answer, &clock);
        assert_eq!(rows.len(), 2, "a cancelled or unknown status is skipped");
        assert_eq!(rows[0].remote_id.as_deref(), Some("3"));
        assert_eq!(rows[0].status, TransactionStatus::Booked);
        assert_eq!(rows[1].remote_id.as_deref(), Some("4"));
        assert_eq!(rows[1].status, TransactionStatus::Pending);
    }

    #[test]
    fn transactions_keep_cash_events_and_skip_position_changes() {
        let answer = json!({
            "items": [
                {
                    "id": "ev-1",
                    "eventType": "TRADING_SAVINGSPLAN_EXECUTED",
                    "timestamp": "2026-01-14T10:00:00Z",
                    "amount": "-42.90",
                    "title": "Buy EXAMPLE FUND",
                    "subtitle": "Savings plan"
                },
                {
                    "id": "ev-2",
                    "eventType": "STOCK_SPLIT",
                    "timestamp": "2026-01-14T10:00:00Z",
                    "amount": "0"
                },
                {
                    "id": "ev-3",
                    "eventType": "DIVIDEND",
                    "timestamp": "2026-01-13T08:00:00Z",
                    "amount": "12.34",
                    "title": "Dividend"
                },
                {
                    "id": "ev-4",
                    "eventType": "CARD_TRANSACTION",
                    "timestamp": "2026-01-13T09:00:00Z",
                    "amount": "-5.00",
                    "deleted": true
                },
                {
                    "id": 5,
                    "eventType": "BANK_TRANSACTION_INCOMING",
                    "timestamp": 1_768_406_400_000_i64,
                    "amount": { "value": "100.00", "currency": "EUR" },
                    "title": "Deposit"
                }
            ],
            "cursors": { "after": "cursor-1" }
        });
        let clock = solde_connector_sdk::Clock::fixed(
            solde_connector_sdk::NaiveDate::from_ymd_opt(2026, 1, 15).expect("valid date"),
        );
        let transactions = transactions(&answer, &clock);
        assert_eq!(
            transactions.len(),
            3,
            "the split and the deleted event are not cash movements"
        );
        assert_eq!(transactions[0].amount_minor, -4_290);
        assert_eq!(transactions[0].label, "Buy EXAMPLE FUND Savings plan");
        assert_eq!(transactions[0].remote_id.as_deref(), Some("ev-1"));
        assert_eq!(transactions[1].amount_minor, 1_234);
        assert_eq!(transactions[1].remote_id.as_deref(), Some("ev-3"));
        assert_eq!(transactions[2].amount_minor, 10_000);
        assert_eq!(transactions[2].remote_id.as_deref(), Some("5"));
        assert_eq!(next_cursor(&answer).as_deref(), Some("cursor-1"));
    }

    #[test]
    fn a_booking_date_uses_the_bank_time_zone() {
        let paris = solde_connector_sdk::Clock::system(solde_connector_sdk::Tz::Europe__Paris);
        let answer = json!([{
            "id": "ev-late",
            "eventType": "DIVIDEND",
            "timestamp": "2026-01-14T23:30:00Z",
            "amount": "1.00",
            "title": "Late dividend"
        }]);
        let rows = transactions(&answer, &paris);
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].booking_date,
            solde_connector_sdk::NaiveDate::from_ymd_opt(2026, 1, 15).expect("valid date"),
            "the bank shows the next day in Paris, not the UTC day"
        );
    }

    #[test]
    fn a_colon_less_offset_keeps_its_instant_for_the_booking_date() {
        let paris = solde_connector_sdk::Clock::system(solde_connector_sdk::Tz::Europe__Paris);
        // 23:30+0100 is 22:30Z: still 14 January in Paris. Dropping the
        // offset would make it 23:30Z, hence 15 January.
        let answer = json!([{
            "id": "ev-offset",
            "eventType": "DIVIDEND",
            "timestamp": "2026-01-14T23:30:00.000+0100",
            "amount": "1.00",
            "title": "Late dividend"
        }]);
        let rows = transactions(&answer, &paris);
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].booking_date,
            solde_connector_sdk::NaiveDate::from_ymd_opt(2026, 1, 14).expect("valid date")
        );
    }

    #[test]
    fn a_page_without_cursors_falls_back_to_the_last_id() {
        let answer = json!({ "items": [{ "id": "a" }, { "id": "b" }] });
        assert_eq!(next_cursor(&answer).as_deref(), Some("b"));
        assert_eq!(next_cursor(&json!({ "items": [] })), None);
        // An explicit null cursor means "no more pages", not "use the id".
        assert_eq!(
            next_cursor(&json!({ "items": [{ "id": "a" }], "cursors": { "after": null } })),
            None
        );
    }

    #[test]
    fn a_quote_reads_the_last_price_its_currency_and_its_instant() {
        let answer = json!({
            "isin": "XX0000000001",
            "last": { "price": "99.10", "timestamp": "2026-01-15T09:30:00Z" },
            "currency": "EUR"
        });
        let (price, currency, at) = quote(&answer).expect("quote");
        assert_eq!(price.to_string(), "99.1");
        assert_eq!(currency, Currency::EUR);
        assert!(at.is_some());
        let flat = json!({ "price": 99.1, "currency": "USD" });
        assert_eq!(
            quote(&flat).map(|(price, currency, _)| (price.to_string(), currency)),
            Some(("99.1".to_owned(), Currency::USD)),
            "the quote keeps the bank's currency"
        );
        // The spike could not name the key inside `last`: `value` is tried too.
        let nested = json!({ "last": { "value": "12.345" } });
        assert_eq!(
            quote(&nested).map(|(price, _, _)| price.to_string()),
            Some("12.345".to_owned())
        );
        assert!(quote(&json!({})).is_none());
    }

    #[test]
    fn account_pairs_carry_the_product_and_drop_duplicates() {
        let answer = json!({
            "authAccountId": "auth-1",
            "accounts": [
                { "securitiesAccountNumber": "SEC-1", "cashAccountNumber": "CASH-1", "productType": "DEFAULT" },
                { "securitiesAccountNumber": "SEC-2", "cashAccountNumber": "CASH-2", "productType": "TAX_WRAPPER" },
                { "securitiesAccountNumber": "SEC-1", "cashAccountNumber": "CASH-1", "productType": "DEFAULT" }
            ]
        });
        let pairs = account_pairs(&answer);
        assert_eq!(pairs.len(), 2);
        assert_eq!(pairs[0].cash.as_deref(), Some("CASH-1"));
        assert_eq!(pairs[1].securities, "SEC-2");
        assert_eq!(pairs[1].cash.as_deref(), Some("CASH-2"));
        assert_eq!(pairs[1].product, "TAX_WRAPPER");
        assert_eq!(product_name("TAX_WRAPPER"), "TR PEA");
        assert_eq!(product_name("DEFAULT"), "TR Titres");
        assert_eq!(product_name("CRYPTO"), "TR Crypto");
        assert_eq!(product_name("what?"), "TR what");
        assert_eq!(product_name(""), "TR Titres");
        assert!(account_pairs(&json!({})).is_empty());
    }

    #[test]
    fn the_cash_account_number_is_chosen_independently_of_the_pair_order() {
        let pair = |securities: &str, cash: Option<&str>, product: &str| AccountPair {
            securities: securities.to_owned(),
            cash: cash.map(str::to_owned),
            product: product.to_owned(),
        };
        let pairs = vec![
            pair("SEC-2", Some("CASH-2"), "CRYPTO"),
            pair("SEC-1", Some("CASH-9"), "DEFAULT"),
            pair("SEC-3", Some("CASH-1"), "TAX_WRAPPER"),
        ];
        assert_eq!(cash_account_number(&pairs).as_deref(), Some("CASH-9"));
        let mut reversed = pairs.clone();
        reversed.reverse();
        assert_eq!(cash_account_number(&reversed).as_deref(), Some("CASH-9"));

        // No DEFAULT pair: the smallest number is stable too.
        let pairs = vec![
            pair("SEC-2", Some("CASH-2"), "CRYPTO"),
            pair("SEC-1", Some("CASH-1"), "TAX_WRAPPER"),
        ];
        assert_eq!(cash_account_number(&pairs).as_deref(), Some("CASH-1"));
        // A pair without a cash number is skipped.
        assert_eq!(cash_account_number(&[pair("SEC-1", None, "DEFAULT")]), None);
    }

    #[test]
    fn the_venue_is_lsx_when_listed_else_the_first() {
        assert_eq!(
            ticker_exchange(&json!({ "exchangeIds": ["TDG", "LSX"] })),
            "LSX"
        );
        assert_eq!(ticker_exchange(&json!({ "exchangeIds": ["TDG"] })), "TDG");
        assert_eq!(
            ticker_exchange(&json!({ "exchangeIds": [{ "slug": "TDG" }] })),
            "TDG",
            "a venue may be an object"
        );
        assert_eq!(ticker_exchange(&json!({})), "LSX");
        assert_eq!(ticker_exchange(&json!({ "exchangeIds": [] })), "LSX");
    }

    #[test]
    fn the_cash_balance_accepts_the_measured_shapes() {
        assert_eq!(cash_minor(&json!(1234.56)), Some(123_456));
        assert_eq!(cash_minor(&json!("1234.56")), Some(123_456));
        assert_eq!(
            cash_minor(&json!({ "amount": "12.34", "currency": "EUR" })),
            Some(1_234)
        );
        assert_eq!(
            cash_minor(&json!([{ "currencyId": "EUR", "amount": 1234.56 }])),
            Some(123_456),
            "the cash topic's measured shape"
        );
        assert_eq!(
            cash_minor(&json!([
                { "currencyId": "USD", "amount": 5 },
                { "currencyId": "EUR", "amount": 7 }
            ])),
            Some(700),
            "the EUR entry wins"
        );
        assert_eq!(
            cash_minor(&json!([{ "currencyId": "USD", "amount": 5 }])),
            None
        );
        assert_eq!(cash_minor(&json!(null)), None);
    }
}
