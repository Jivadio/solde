// SPDX-License-Identifier: AGPL-3.0-or-later
//! Accounts (the synthesis) and transactions (the PFM endpoint).
//!
//! Every call carries the Bearer token only. The token lives 269 seconds and
//! cannot be refreshed: when it is about to expire, or the bank answers
//! `401`, a new one is minted from the session cookie (once per request).
//!
//! Amounts are JSON numbers with two decimals. They are turned into integer
//! minor units from their decimal text, never through float arithmetic (see
//! [`amount_minor`]).

use std::collections::BTreeSet;

use serde_json::{Map, Value};
use solde_connector_sdk::http::{HttpRequest, HttpResponse, Url};
use solde_connector_sdk::ids::synthesize_remote_ids;
use solde_connector_sdk::{
    AccountKind, ConnectorError, Currency, NaiveDate, RemoteAccount, RemoteAccountId,
    RemoteTransaction, TransactionStatus,
};

use crate::login::status_error;
use crate::protocol;
use crate::{BanquePopulaire, Live};

/// Rows per page, as the bank's web app asks.
pub const PAGE_SIZE: usize = 50;
/// The deepest a sync pages one account: 5 000 rows, far beyond the
/// backfill window. Reaching it means the paging no longer ends.
const MAX_PAGES: usize = 100;
/// Pending rows are few; this bounds their listing.
const MAX_PENDING_PAGES: usize = 4;
/// Remote id prefix of a contract without transactions (no PFM id).
const NO_PFM_PREFIX: &str = "contract:";

impl BanquePopulaire {
    /// `GET url` with the access token, minting a new token once when the
    /// bank says the current one expired.
    async fn get(&self, live: &mut Live, url: Url) -> Result<HttpResponse, ConnectorError> {
        if !protocol::host_allowed(&url) {
            return Err(ConnectorError::broken(
                "a request outside https://*.banquepopulaire.fr",
            ));
        }
        for attempt in 0..2 {
            let token = self.token(live).await?;
            let request = HttpRequest::get(url.clone())
                .bearer(&token)
                .header("accept", "application/hal+json, application/json");
            let response = self.http.send(request).await?;
            match response.status() {
                s if (200..300).contains(&s) => return Ok(response),
                401 if attempt == 0 => live.token = None,
                401 | 403 => return Err(ConnectorError::SessionExpired),
                s => return Err(status_error("data", s)),
            }
        }
        Err(ConnectorError::SessionExpired)
    }

    pub(crate) async fn fetch_accounts(
        &self,
        live: &mut Live,
    ) -> Result<Vec<RemoteAccount>, ConnectorError> {
        let url = protocol::bank_url(&format!(
            "{}/contract/v2/augmentedSynthesisViews?{}",
            live.config.auth_rs_url,
            protocol::SYNTHESIS_QUERY
        ))?;
        let synthesis: Value = self.get(live, url).await?.json()?;
        parse_accounts(&synthesis)
    }

    pub(crate) async fn fetch_transactions(
        &self,
        live: &mut Live,
        account: &RemoteAccountId,
        since: NaiveDate,
    ) -> Result<Vec<RemoteTransaction>, ConnectorError> {
        if account.as_str().starts_with(NO_PFM_PREFIX) {
            // A contract without a PFM id has no transactions to list.
            return Ok(Vec::new());
        }
        // Which days are complete is decided once, before the first request.
        let last_complete_day = self.clock.last_complete_day();

        let pending = self
            .pages(live, account.as_str(), Pass::Pending, since)
            .await?;
        let pending_ids: BTreeSet<String> = pending
            .iter()
            .filter_map(|tx| tx.remote_id.clone())
            .collect();
        let mut out: Vec<RemoteTransaction> = self
            .pages(live, account.as_str(), Pass::Booked, since)
            .await?
            .into_iter()
            .filter(|tx| tx.booking_date >= since)
            // A row listed as pending is pending, whichever list shows it.
            .filter(|tx| {
                tx.remote_id
                    .as_ref()
                    .is_none_or(|id| !pending_ids.contains(id))
            })
            .collect();
        out.extend(pending);
        Ok(synthesize_remote_ids(out, last_complete_day))
    }

    /// Pages the PFM transactions of one account, newest first, 50 rows a
    /// page by `skip`, until a short page, the announced total, or a page
    /// reaching before `since`.
    async fn pages(
        &self,
        live: &mut Live,
        pfm_id: &str,
        pass: Pass,
        since: NaiveDate,
    ) -> Result<Vec<RemoteTransaction>, ConnectorError> {
        let max_pages = match pass {
            Pass::Booked => MAX_PAGES,
            Pass::Pending => MAX_PENDING_PAGES,
        };
        let mut out = Vec::new();
        let mut skip = 0_usize;
        for _ in 0..max_pages {
            let mut url = protocol::bank_url(&format!(
                "{}{}",
                live.config.rs_ext_origin(),
                protocol::PFM_PATH
            ))?;
            {
                let mut query = url.query_pairs_mut();
                query
                    .append_pair("businessType", "UserProfile")
                    .append_pair("include", "Merchant")
                    .append_pair("take", &PAGE_SIZE.to_string())
                    .append_pair("skip", &skip.to_string())
                    .append_pair("orderBy", "ByParsedData")
                    .append_pair("parsedDataNameToOrderBy", "accountingDate")
                    .append_pair("includeSummary", "true")
                    .append_pair("useAndSearchForParsedData", "false")
                    .append_pair("accountIds", pfm_id);
                if pass == Pass::Pending {
                    query.append_pair("status", "WD");
                }
            }
            let response = self.get(live, url).await?;
            let total = response
                .header("x-total-count")
                .and_then(|total| total.trim().parse::<usize>().ok());
            let page: Value = response.json()?;
            let total = total.or_else(|| {
                page.pointer("/meta/totalCount")
                    .and_then(Value::as_u64)
                    .and_then(|n| usize::try_from(n).ok())
            });
            let rows = rows(&page)?;
            let mut reached_since = false;
            for row in rows {
                let tx = parse_transaction(row, pass)?;
                reached_since |= tx.booking_date < since;
                out.push(tx);
            }
            skip += rows.len();
            let done = rows.len() < PAGE_SIZE
                || total.is_some_and(|total| skip >= total)
                || (pass == Pass::Booked && reached_since);
            if done {
                return Ok(out);
            }
        }
        match pass {
            Pass::Booked => Err(ConnectorError::broken("too many transaction pages")),
            Pass::Pending => Ok(out),
        }
    }
}

/// Which list of the PFM endpoint is read.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Pass {
    Booked,
    /// The same endpoint with `status=WD`: rows not booked yet.
    Pending,
}

/// The contracts of the synthesis that Solde knows how to show. A contract
/// is any object carrying a `contractPfmId` key (`null` included); cards
/// (under `augmentedCards`) are not accounts. Families the connector does
/// not know are left out, never a failure.
pub fn parse_accounts(synthesis: &Value) -> Result<Vec<RemoteAccount>, ConnectorError> {
    let mut contracts = Vec::new();
    collect_contracts(synthesis, &mut contracts);
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for contract in contracts {
        let Some(account) = parse_contract(contract)? else {
            continue;
        };
        if seen.insert(account.remote_id.clone()) {
            out.push(account);
        }
    }
    Ok(out)
}

fn collect_contracts<'v>(value: &'v Value, out: &mut Vec<&'v Map<String, Value>>) {
    match value {
        Value::Object(map) if map.contains_key("contractPfmId") => out.push(map),
        Value::Object(map) => {
            for (key, inner) in map {
                if key != "augmentedCards" {
                    collect_contracts(inner, out);
                }
            }
        }
        Value::Array(items) => items.iter().for_each(|inner| collect_contracts(inner, out)),
        _ => {}
    }
}

fn parse_contract(contract: &Map<String, Value>) -> Result<Option<RemoteAccount>, ConnectorError> {
    let Some(kind) = family(contract) else {
        return Ok(None);
    };
    let remote_id = match contract.get("contractPfmId").and_then(code) {
        Some(pfm_id) => pfm_id,
        None => {
            let identification = contract.get("identification");
            let Some(id) = ["contractId", "id"].iter().find_map(|key| {
                contract
                    .get(*key)
                    .or_else(|| identification?.get(*key))
                    .and_then(code)
            }) else {
                return Ok(None);
            };
            format!("{NO_PFM_PREFIX}{id}")
        }
    };
    let name = ["label", "productLabel", "contractLabel", "name"]
        .iter()
        .find_map(|key| text(contract.get(*key)?))
        .unwrap_or_else(|| "Banque Populaire".to_owned());
    let balance = ["balance", "accountingBalance"]
        .iter()
        .find_map(|key| contract.get(*key).filter(|v| v.is_object()));
    let currency = balance
        .and_then(|b| b.get("currencyCode"))
        .map(currency)
        .transpose()?
        .unwrap_or(Currency::EUR);
    let balance_minor = match balance.and_then(|b| b.get("value")) {
        None | Some(Value::Null) => None,
        Some(value) => Some(amount_minor(value, currency)?),
    };
    let iban = contract
        .get("iban")
        .or_else(|| contract.get("identification")?.get("iban"))
        .and_then(Value::as_str)
        .map(|iban| iban.split_whitespace().collect::<String>())
        .filter(|iban| !iban.is_empty());
    Ok(Some(
        RemoteAccount::new(RemoteAccountId::new(remote_id), kind, name, currency)
            .with_iban(iban)
            .with_balance_minor(balance_minor),
    ))
}

/// The account kind from the family code: `1` current account, `2` credit
/// (the revolving credit is `2/11`), `3` savings (`3/01` is both Livret A
/// and Livret Jeune). Other families (placements among them) are not read
/// yet.
fn family(contract: &Map<String, Value>) -> Option<AccountKind> {
    let family = ["productFamilyPFM", "productFamilyCode", "familyCode"]
        .iter()
        .find_map(|key| contract.get(*key).and_then(code))?;
    // `3/01` written as one code.
    let family = family.split('/').next().unwrap_or_default().trim();
    match family.trim_start_matches('0') {
        "1" => Some(AccountKind::Checking),
        "2" => Some(AccountKind::Loan),
        "3" => Some(AccountKind::Savings),
        _ => None,
    }
}

/// A code given as a string, a number, or an object with a `code`.
fn code(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.trim().to_owned()).filter(|t| !t.is_empty()),
        Value::Number(number) => Some(number.to_string()),
        Value::Object(map) => map.get("code").and_then(code),
        _ => None,
    }
}

/// Text given as a string or as an object with a `label`. Untrusted.
fn text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.trim().to_owned()).filter(|t| !t.is_empty()),
        Value::Object(map) => map.get("label").and_then(text),
        _ => None,
    }
}

fn currency(value: &Value) -> Result<Currency, ConnectorError> {
    let text = code(value).ok_or_else(|| ConnectorError::broken("missing currency"))?;
    Currency::new(&text).map_err(|e| ConnectorError::broken(e.to_string()))
}

/// The most significant digits a JSON number may carry and still come back
/// exactly from its `f64`: up to 15, the shortest text that round-trips is
/// the bank's own decimal text.
const EXACT_DIGITS: usize = 15;

/// A JSON amount (`-42.9`, `1250`, `"12.50"`) in minor units of `currency`.
///
/// Without `serde_json`'s `arbitrary_precision`, a decimal number is held as
/// an `f64`. Its display is the shortest decimal text that maps back to the
/// same `f64`; for a number of at most 15 significant digits, that is
/// exactly the number the bank wrote. The connector therefore parses that
/// text into minor units (no float arithmetic), and refuses a longer or
/// exponent-written number instead of rounding it.
pub fn amount_minor(value: &Value, currency: Currency) -> Result<i64, ConnectorError> {
    let invalid = || ConnectorError::broken("invalid amount");
    let text = match value {
        Value::Number(number) => {
            let text = number.to_string();
            if number.is_f64() {
                let digits = text
                    .bytes()
                    .skip_while(|b| matches!(b, b'-' | b'0' | b'.'))
                    .filter(u8::is_ascii_digit)
                    .count();
                if text.contains(['e', 'E']) || digits > EXACT_DIGITS {
                    return Err(invalid());
                }
            }
            text
        }
        Value::String(text) => text.trim().to_owned(),
        _ => return Err(invalid()),
    };
    currency.parse_minor(&text).ok_or_else(invalid)
}

/// The rows of a PFM page: the page itself when it is an array, else its
/// `data` (or `transactions`, `items`, `content`, `results`) array.
fn rows(page: &Value) -> Result<&[Value], ConnectorError> {
    if let Some(items) = page.as_array() {
        return Ok(items);
    }
    ["data", "transactions", "items", "content", "results"]
        .iter()
        .find_map(|key| page.get(*key).and_then(Value::as_array))
        .map(Vec::as_slice)
        .ok_or_else(|| ConnectorError::broken("a transaction page without rows"))
}

fn parse_transaction(row: &Value, pass: Pass) -> Result<RemoteTransaction, ConnectorError> {
    let parsed = row.get("parsedData").unwrap_or(&Value::Null);
    let booking = parsed
        .get("accountingDate")
        .or_else(|| row.get("date"))
        .and_then(Value::as_str)
        .ok_or_else(|| ConnectorError::broken("a transaction without a date"))?;
    let booking_date = date(booking)?;
    let currency = row
        .get("currency")
        .map(currency)
        .transpose()?
        .unwrap_or(Currency::EUR);
    let amount = row
        .get("amount")
        .ok_or_else(|| ConnectorError::broken("a transaction without an amount"))?;
    let label = row
        .get("text")
        .and_then(text)
        .or_else(|| parsed.get("originalText").and_then(text))
        .unwrap_or_default();
    let pending = pass == Pass::Pending
        || parsed
            .get("status")
            .and_then(Value::as_str)
            .is_some_and(|status| status.eq_ignore_ascii_case("WD"));
    let status = if pending {
        TransactionStatus::Pending
    } else {
        TransactionStatus::Booked
    };
    Ok(RemoteTransaction::new(
        booking_date,
        amount_minor(amount, currency)?,
        currency,
        label,
        status,
    )
    .with_remote_id(row.get("id").and_then(code)))
}

/// `2026-03-14` or `2026-03-14T00:00:00...`.
fn date(text: &str) -> Result<NaiveDate, ConnectorError> {
    text.get(..10)
        .and_then(|day| NaiveDate::parse_from_str(day, "%Y-%m-%d").ok())
        .ok_or_else(|| ConnectorError::broken("invalid date"))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn amounts_are_read_from_their_decimal_text() {
        let eur = Currency::EUR;
        assert_eq!(amount_minor(&json!(-42.9), eur), Ok(-4290));
        assert_eq!(amount_minor(&json!(0.1), eur), Ok(10));
        assert_eq!(amount_minor(&json!(1250), eur), Ok(125_000));
        assert_eq!(amount_minor(&json!(1234567.89), eur), Ok(123_456_789));
        assert_eq!(amount_minor(&json!(-0.07), eur), Ok(-7));
        assert_eq!(amount_minor(&json!("12.50"), eur), Ok(1250));
        assert!(amount_minor(&json!(0.001), eur).is_err(), "sub-cent");
        assert!(amount_minor(&json!(1e20), eur).is_err(), "exponent");
        assert!(
            amount_minor(&json!(1234567890123.4567), eur).is_err(),
            "beyond 15 significant digits"
        );
        assert!(amount_minor(&json!(true), eur).is_err());
    }

    #[test]
    fn known_families_become_accounts_and_the_rest_is_left_out() {
        let synthesis = json!({ "_embedded": { "contracts": [
            { "contractPfmId": "pfm-1", "label": "CURRENT", "productFamilyPFM": { "code": "1" },
              "balance": { "value": 10.5, "currencyCode": "EUR" },
              "augmentedCards": [{ "contractPfmId": "card", "productFamilyPFM": "1" }] },
            { "contractPfmId": "pfm-2", "label": "SAVINGS", "productFamilyPFM": "3/01",
              "balance": { "value": 100, "currencyCode": { "code": "EUR" } } },
            { "contractPfmId": null, "contractId": "c-3", "label": "CREDIT",
              "productFamilyPFM": 2, "balance": null },
            { "contractPfmId": "pfm-4", "label": "PLACEMENT", "productFamilyPFM": "4" },
            { "contractPfmId": null, "label": "NO ID", "productFamilyPFM": "2" }
        ]}});
        let accounts = parse_accounts(&synthesis).expect("accounts");
        let summary: Vec<_> = accounts
            .iter()
            .map(|a| (a.remote_id.as_str(), a.kind, a.balance_minor))
            .collect();
        assert_eq!(
            summary,
            [
                ("pfm-1", AccountKind::Checking, Some(1050)),
                ("pfm-2", AccountKind::Savings, Some(10_000)),
                ("contract:c-3", AccountKind::Loan, None),
            ]
        );
    }

    #[test]
    fn rows_are_found_and_read() {
        let page = json!({ "data": [
            { "id": "t1", "amount": -3.2, "currency": "EUR", "text": "CARD PAYMENT",
              "date": "2026-01-10T00:00:00", "parsedData": { "accountingDate": "2026-01-12" } },
            { "id": "t2", "amount": 5, "currency": "EUR", "date": "2026-01-09",
              "parsedData": { "originalText": "TRANSFER", "status": "WD" } }
        ]});
        let rows = rows(&page).expect("rows");
        let first = parse_transaction(&rows[0], Pass::Booked).expect("row");
        assert_eq!(
            first.booking_date,
            NaiveDate::from_ymd_opt(2026, 1, 12).unwrap()
        );
        assert_eq!(first.amount_minor, -320);
        assert_eq!(first.status, TransactionStatus::Booked);
        let second = parse_transaction(&rows[1], Pass::Booked).expect("row");
        assert_eq!(second.label, "TRANSFER");
        assert_eq!(second.status, TransactionStatus::Pending);
        assert!(super::rows(&json!({ "meta": {} })).is_err());
    }
}
