// SPDX-License-Identifier: AGPL-3.0-or-later
//! Accounts (synthesis) and transactions (PFM), measured without keeping any
//! value: counts, field names, protocol codes, date spans, and whether every
//! amount parses into integer minor units.
//!
//! The analysers are pure functions over `serde_json::Value`, unit-tested with
//! fake data. With the `arbitrary_precision` feature (see `Cargo.toml`), a JSON
//! number's `to_string()` is the exact text the bank sent, so amounts are
//! parsed from their digits and never pass through an `f64`.

use std::collections::{BTreeMap, BTreeSet};

use chrono::NaiveDate;
use serde_json::Value;
use solde_connector_sdk::Currency;

use crate::protocol::code_or_redacted;

/// Rows per page, as the web app asks. [live]
pub const PAGE_SIZE: usize = 50;

/// The synthesis query of the customer area. [live]
pub const SYNTHESIS_QUERY: &str =
    "pfmCharacteristicsIndicator=true&productFamilyPFM=1,2,3,4,6,7,17,18,20,19";

/// One contract of the synthesis, reduced to what the report may say.
pub struct Contract {
    /// Family / sub-family codes found under keys naming a family or product
    /// type (`path=code`), e.g. `productFamilyPFM.code=1`.
    pub family: Vec<String>,
    /// The PFM account id: used for the transactions query, never printed.
    pub pfm_id: Option<String>,
    pub cards: usize,
    /// Amount objects (`{value, currencyCode}`) found in the contract.
    pub amounts: AmountTally,
    pub fields: BTreeSet<String>,
}

#[derive(Default, Clone, Copy)]
pub struct AmountTally {
    pub parsed: usize,
    pub null: usize,
    pub failed: usize,
}

impl AmountTally {
    fn add(&mut self, other: AmountTally) {
        self.parsed += other.parsed;
        self.null += other.null;
        self.failed += other.failed;
    }
}

pub struct Synthesis {
    pub root_fields: Vec<String>,
    pub contracts: Vec<Contract>,
}

/// Finds the contracts: every object that carries a `contractPfmId` key
/// (`null` included). [live]
pub fn analyse_synthesis(value: &Value) -> Synthesis {
    let mut contracts = Vec::new();
    collect_contracts(value, &mut contracts);
    Synthesis {
        root_fields: value
            .as_object()
            .map(|map| map.keys().cloned().collect())
            .unwrap_or_default(),
        contracts,
    }
}

fn collect_contracts(value: &Value, out: &mut Vec<Contract>) {
    match value {
        Value::Object(map) if map.contains_key("contractPfmId") => {
            out.push(contract(map));
        }
        Value::Object(map) => map.values().for_each(|inner| collect_contracts(inner, out)),
        Value::Array(items) => items.iter().for_each(|inner| collect_contracts(inner, out)),
        _ => {}
    }
}

fn contract(map: &serde_json::Map<String, Value>) -> Contract {
    let pfm_id = match map.get("contractPfmId") {
        Some(Value::String(text)) if !text.is_empty() => Some(text.clone()),
        Some(Value::Number(number)) => Some(number.to_string()),
        _ => None,
    };
    let mut family = BTreeSet::new();
    family_codes(map, "", false, &mut family);
    let mut amounts = AmountTally::default();
    let object = Value::Object(map.clone());
    tally_amounts(&object, &mut amounts);
    Contract {
        family: family.into_iter().collect(),
        pfm_id,
        cards: map
            .get("augmentedCards")
            .and_then(Value::as_array)
            .map_or(0, Vec::len),
        amounts,
        fields: map.keys().cloned().collect(),
    }
}

fn family_codes(
    map: &serde_json::Map<String, Value>,
    prefix: &str,
    inside: bool,
    out: &mut BTreeSet<String>,
) {
    for (key, value) in map {
        let path = format!("{prefix}{key}");
        let lower = key.to_ascii_lowercase();
        let named = lower.contains("family") || lower.contains("producttype");
        match value {
            Value::Object(inner) if prefix.matches('.').count() < 3 => {
                family_codes(inner, &format!("{path}."), inside || named, out);
            }
            Value::String(text) if (named || (inside && lower == "code")) && is_code(text) => {
                out.insert(format!("{path}={text}"));
            }
            Value::Number(number) if named || (inside && lower == "code") => {
                let text = number.to_string();
                if is_code(&text) {
                    out.insert(format!("{path}={text}"));
                }
            }
            _ => {}
        }
    }
}

/// A short code (`1`, `01`, `11`, `PEL`), never free text or an id.
fn is_code(text: &str) -> bool {
    !text.is_empty() && text.len() <= 6 && text.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// Counts every `{value, currencyCode}` object under `value`.
fn tally_amounts(value: &Value, tally: &mut AmountTally) {
    match value {
        Value::Object(map) => {
            if let Some(currency) = map.get("currencyCode")
                && map.contains_key("value")
            {
                tally.add(parse_amount(map.get("value"), Some(currency)));
            }
            map.values().for_each(|inner| tally_amounts(inner, tally));
        }
        Value::Array(items) => items.iter().for_each(|inner| tally_amounts(inner, tally)),
        _ => {}
    }
}

/// Parses one amount into minor units, from the number's text. The result is
/// only counted, never kept.
pub fn parse_amount(amount: Option<&Value>, currency: Option<&Value>) -> AmountTally {
    let mut tally = AmountTally::default();
    let text = match amount {
        None | Some(Value::Null) => {
            tally.null += 1;
            return tally;
        }
        Some(Value::Number(number)) => number.to_string(),
        Some(Value::String(text)) => text.clone(),
        Some(_) => {
            tally.failed += 1;
            return tally;
        }
    };
    let code = match currency {
        Some(Value::String(code)) => Some(code.as_str()),
        Some(Value::Object(map)) => map
            .get("code")
            .or_else(|| map.get("currencyCode"))
            .and_then(Value::as_str),
        _ => None,
    }
    .unwrap_or("EUR");
    match Currency::new(code)
        .ok()
        .and_then(|currency| currency.parse_minor(&text))
    {
        Some(_) => tally.parsed += 1,
        None => tally.failed += 1,
    }
    tally
}

/// What one page of PFM transactions holds.
pub struct Page {
    /// Where the rows were: `(root)` or the key of the array.
    pub rows_key: String,
    pub rows: usize,
    pub meta_fields: Vec<String>,
    pub fields: BTreeMap<String, usize>,
    pub parsed_data_fields: BTreeMap<String, usize>,
    pub codes: BTreeMap<String, usize>,
    pub amounts: AmountTally,
    pub dates: Vec<NaiveDate>,
    pub currencies: BTreeSet<String>,
}

/// Reads one page. [live]: rows carry `amount` (a JSON number), `currency`,
/// `date` and `parsedData{status, transactionTypeCode, ...}`.
pub fn analyse_page(value: &Value) -> Page {
    let (rows_key, rows) = rows(value);
    let mut page = Page {
        rows_key,
        rows: rows.len(),
        meta_fields: value
            .get("meta")
            .and_then(Value::as_object)
            .map(|meta| meta.keys().cloned().collect())
            .unwrap_or_default(),
        fields: BTreeMap::new(),
        parsed_data_fields: BTreeMap::new(),
        codes: BTreeMap::new(),
        amounts: AmountTally::default(),
        dates: Vec::new(),
        currencies: BTreeSet::new(),
    };
    for row in rows {
        let Some(map) = row.as_object() else {
            continue;
        };
        for key in map.keys() {
            *page.fields.entry(key.clone()).or_default() += 1;
        }
        page.amounts
            .add(parse_amount(map.get("amount"), map.get("currency")));
        if let Some(Value::String(code)) = map.get("currency")
            && is_code(code)
        {
            page.currencies.insert(code.clone());
        }
        if let Some(date) = map.get("date").and_then(Value::as_str).and_then(date) {
            page.dates.push(date);
        }
        if let Some(parsed) = map.get("parsedData").and_then(Value::as_object) {
            for (key, value) in parsed {
                *page.parsed_data_fields.entry(key.clone()).or_default() += 1;
                if matches!(
                    key.as_str(),
                    "status" | "transactionTypeCode" | "transactionGranularityCode"
                ) && let Some(code) = value.as_str()
                {
                    *page
                        .codes
                        .entry(format!("{key}={}", code_or_redacted(code)))
                        .or_default() += 1;
                }
            }
        }
    }
    page
}

fn rows(value: &Value) -> (String, &[Value]) {
    if let Some(items) = value.as_array() {
        return ("(root)".to_owned(), items);
    }
    let Some(map) = value.as_object() else {
        return ("(none)".to_owned(), &[]);
    };
    for key in ["data", "transactions", "items", "content", "results"] {
        if let Some(items) = map.get(key).and_then(Value::as_array) {
            return (key.to_owned(), items);
        }
    }
    map.iter()
        .find_map(|(key, inner)| {
            inner
                .as_array()
                .filter(|items| items.first().is_some_and(Value::is_object))
                .map(|items| (key.clone(), items.as_slice()))
        })
        .unwrap_or_else(|| ("(none)".to_owned(), &[]))
}

/// `2026-03-14` or `2026-03-14T00:00:00...`.
fn date(text: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(text.get(..10)?, "%Y-%m-%d").ok()
}

/// Why paging stopped, for the report.
pub fn stop_reason(rows: usize, total: Option<usize>, seen: usize) -> Option<String> {
    if rows == 0 {
        return Some("an empty page".to_owned());
    }
    if let Some(total) = total
        && seen >= total
    {
        return Some(format!(
            "all {total} rows announced by X-Total-Count were read"
        ));
    }
    if rows < PAGE_SIZE {
        return Some(format!("a short page ({rows} < {PAGE_SIZE} rows)"));
    }
    None
}

/// Everything measured on one account.
#[derive(Default)]
pub struct AccountReport {
    pub family: Vec<String>,
    pub pages: usize,
    pub rows: usize,
    pub total_count: Option<usize>,
    pub rows_key: String,
    pub meta_fields: Vec<String>,
    pub fields: BTreeMap<String, usize>,
    pub parsed_data_fields: BTreeMap<String, usize>,
    pub codes: BTreeMap<String, usize>,
    pub amounts: AmountTally,
    pub currencies: BTreeSet<String>,
    pub oldest: Option<NaiveDate>,
    pub newest: Option<NaiveDate>,
    pub stopped: String,
    pub token_mints: usize,
}

impl AccountReport {
    pub fn absorb(&mut self, page: Page) {
        self.pages += 1;
        self.rows += page.rows;
        if self.rows_key.is_empty() {
            self.rows_key = page.rows_key;
        }
        if self.meta_fields.is_empty() {
            self.meta_fields = page.meta_fields;
        }
        merge(&mut self.fields, page.fields);
        merge(&mut self.parsed_data_fields, page.parsed_data_fields);
        merge(&mut self.codes, page.codes);
        self.amounts.add(page.amounts);
        self.currencies.extend(page.currencies);
        for date in page.dates {
            self.oldest = Some(self.oldest.map_or(date, |held| held.min(date)));
            self.newest = Some(self.newest.map_or(date, |held| held.max(date)));
        }
    }

    pub fn span_days(&self) -> Option<i64> {
        Some((self.newest? - self.oldest?).num_days())
    }

    /// Days between the oldest row and today.
    pub fn depth_days(&self) -> Option<i64> {
        Some((chrono::Utc::now().date_naive() - self.oldest?).num_days())
    }
}

fn merge(into: &mut BTreeMap<String, usize>, from: BTreeMap<String, usize>) {
    for (key, count) in from {
        *into.entry(key).or_default() += count;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Obviously fake data: no real label, amount or id.
    const FAKE_SYNTHESIS: &str = r#"{
        "_links": {},
        "contracts": [
            { "identification": { "productFamilyPFM": { "code": "1" } },
              "contractPfmId": "fake-pfm-1",
              "balance": { "value": 1234.50, "currencyCode": "EUR" },
              "augmentedCards": [ { "cardCreditIndicator": true } ] },
            { "productFamilyPFM": "2", "productTypeCode": "11",
              "contractPfmId": null,
              "balance": null },
            { "productFamilyPFM": "3", "productTypeCode": "01",
              "contractPfmId": "fake-pfm-3",
              "balance": { "value": 10.00, "currencyCode": "EUR" },
              "ceiling": { "value": 99999999.999, "currencyCode": "EUR" } }
        ]
    }"#;

    #[test]
    fn the_synthesis_lists_contracts_families_and_amounts() {
        let value: Value = serde_json::from_str(FAKE_SYNTHESIS).expect("parse");
        let synthesis = analyse_synthesis(&value);
        assert_eq!(synthesis.contracts.len(), 3);
        let current = &synthesis.contracts[0];
        assert_eq!(current.pfm_id.as_deref(), Some("fake-pfm-1"));
        assert_eq!(current.cards, 1);
        assert_eq!(
            current.family,
            vec!["identification.productFamilyPFM.code=1"]
        );
        assert_eq!(current.amounts.parsed, 1);
        let credit = &synthesis.contracts[1];
        assert!(credit.pfm_id.is_none());
        assert_eq!(
            credit.family,
            vec!["productFamilyPFM=2", "productTypeCode=11"]
        );
        // Three decimals do not fit EUR: counted as a failure, not rounded.
        let savings = &synthesis.contracts[2];
        assert_eq!(savings.amounts.parsed, 1);
        assert_eq!(savings.amounts.failed, 1);
    }

    #[test]
    fn amounts_are_parsed_from_their_text_not_a_float() {
        // 0.1 + 0.2 style values that an f64 would not hold exactly.
        let value: Value =
            serde_json::from_str(r#"{"a": 0.30, "b": -42.90, "c": 12, "d": 1e3}"#).expect("parse");
        assert_eq!(value["a"].to_string(), "0.30");
        let eur = Some(Value::String("EUR".to_owned()));
        assert_eq!(parse_amount(value.get("a"), eur.as_ref()).parsed, 1);
        assert_eq!(parse_amount(value.get("b"), eur.as_ref()).parsed, 1);
        assert_eq!(parse_amount(value.get("c"), eur.as_ref()).parsed, 1);
        // Exponent notation is not a plain decimal: reported as a failure.
        assert_eq!(parse_amount(value.get("d"), eur.as_ref()).failed, 1);
        assert_eq!(parse_amount(None, eur.as_ref()).null, 1);
        assert_eq!(
            Currency::EUR.parse_minor(&value["b"].to_string()),
            Some(-4290)
        );
    }

    fn fake_row(day: u32, amount: &str) -> String {
        format!(
            r#"{{ "id": "fake-{day}", "amount": {amount}, "currency": "EUR",
                 "text": "FAKE LABEL", "date": "2026-01-{day:02}T00:00:00",
                 "accountId": "fake-pfm-1", "categoryId": 0,
                 "parsedData": {{ "status": "AC", "transactionTypeCode": "CB",
                                  "originalText": "FAKE" }} }}"#
        )
    }

    #[test]
    fn a_page_reports_fields_codes_dates_and_parsing() {
        let text = format!(
            r#"{{ "data": [{}, {}], "meta": {{ "totalCount": 2, "nextPageToken": null }} }}"#,
            fake_row(3, "-12.50"),
            fake_row(28, "100.00")
        );
        let value: Value = serde_json::from_str(&text).expect("parse");
        let page = analyse_page(&value);
        assert_eq!(page.rows_key, "data");
        assert_eq!(page.rows, 2);
        assert_eq!(page.meta_fields, vec!["nextPageToken", "totalCount"]);
        assert_eq!(page.amounts.parsed, 2);
        assert_eq!(page.fields.get("parsedData"), Some(&2));
        assert_eq!(page.codes.get("status=AC"), Some(&2));
        assert_eq!(page.codes.get("transactionTypeCode=CB"), Some(&2));

        let mut report = AccountReport::default();
        report.absorb(page);
        assert_eq!(report.span_days(), Some(25));
        assert!(report.currencies.contains("EUR"));
    }

    #[test]
    fn a_root_array_is_a_page_too() {
        let value: Value =
            serde_json::from_str(&format!("[{}]", fake_row(1, "1.00"))).expect("parse");
        assert_eq!(analyse_page(&value).rows_key, "(root)");
    }

    #[test]
    fn paging_stops_for_a_reason() {
        assert!(stop_reason(PAGE_SIZE, Some(1000), 100).is_none());
        assert!(stop_reason(PAGE_SIZE, Some(100), 100).is_some());
        assert!(stop_reason(12, None, 112).is_some());
        assert!(stop_reason(0, None, 0).is_some());
    }
}
