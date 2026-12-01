// SPDX-License-Identifier: AGPL-3.0-or-later
//! The three questions the issue asks the spike to answer, measured on the live
//! account: does `portfolio` list positions, does `timelineTransactions` reach
//! back 90 days, and does `ticker` push quotes.
//!
//! The probe collects *shapes*: counts, field names, date spans. It never keeps
//! a label, an amount, an ISIN or a price in the report.
//!
//! Failures are evidence too, so a failed topic does not throw away what the
//! other topics answered, and a failed page keeps the pages already read.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use serde_json::Value;

use crate::client::TrClient;
use crate::error::Result;
use crate::protocol;
use crate::ws_session::{Event, WsSession};

/// How far back the timeline must reach for the go/no-go (issue #34).
pub const HISTORY_DAYS: i64 = 90;

#[derive(Debug, Default)]
pub struct ProbeReport {
    pub portfolio: Option<PortfolioReport>,
    pub timeline: Option<TimelineReport>,
    pub quotes: Vec<QuoteReport>,
    /// What could not be measured, and why. Never holds account data.
    pub notes: Vec<String>,
}

#[derive(Debug)]
pub struct PortfolioReport {
    /// Which topic answered.
    pub topic: String,
    /// How the answer was shaped, e.g. `object with positions[]`.
    pub shape: String,
    pub positions: usize,
    /// Field name to how many positions carried it.
    pub fields: BTreeMap<String, usize>,
    pub instruments: usize,
    /// Kept in memory for the quote probe only; never rendered.
    pub isins: Vec<String>,
}

#[derive(Debug)]
pub struct TimelineReport {
    pub pages: usize,
    pub items: usize,
    /// Which field the next page cursor came from.
    pub cursor_source: String,
    /// Why the loop stopped: `cursor exhausted`, `90-day goal reached`, a page
    /// limit, a failed page… This is what tells a row limit from a time limit.
    pub stopped: String,
    /// Days between the oldest and the newest item.
    pub span_days: Option<i64>,
    pub oldest: Option<String>,
    pub newest: Option<String>,
    /// How the `timestamp` field is encoded, e.g. `number (milliseconds)`.
    pub timestamp_shape: String,
    /// Distinct `eventType` values and how often each appeared: schema, not data.
    pub event_types: BTreeMap<String, usize>,
    pub fields: BTreeMap<String, usize>,
    pub with_amount: usize,
    pub with_label: usize,
    pub with_timestamp: usize,
}

#[derive(Debug)]
pub struct QuoteReport {
    /// 1-based index of the probed instrument; the ISIN stays out of the report.
    pub target: usize,
    pub frames: usize,
    pub fields: BTreeMap<String, usize>,
    /// Field name to the JSON type it carried, e.g. `last: string`.
    pub field_types: BTreeMap<String, String>,
    pub has_numeric_price: bool,
}

pub async fn run(
    client: &mut TrClient,
    ws: &mut WsSession,
    pages: usize,
    quote_seconds: u64,
    deep: bool,
) -> ProbeReport {
    let mut report = ProbeReport::default();

    // Control first: tells "the connection is fine, this topic is refused"
    // apart from "nothing can be subscribed on this connection".
    match cash(ws).await {
        Ok(fields) => report.notes.push(format!(
            "control topic `cash` answered ({fields} top-level field(s))"
        )),
        Err(err) => report
            .notes
            .push(format!("control topic `cash` failed: {err}")),
    }

    let portfolio = match portfolio(ws).await {
        Ok(found) => Some(found),
        Err(err) => {
            report
                .notes
                .push(format!("the `portfolio` topic failed: {err}"));
            // pytr's alternative, which needs the securities account number.
            match compact_portfolio(client, ws).await {
                Ok(found) => {
                    report.notes.push(
                        "`compactPortfolioByType` answered where `portfolio` did not".to_owned(),
                    );
                    Some(found)
                }
                Err(err) => {
                    report
                        .notes
                        .push(format!("`compactPortfolioByType` failed: {err}"));
                    None
                }
            }
        }
    };

    if let Some(portfolio) = portfolio {
        let targets = portfolio.isins.clone();
        report.portfolio = Some(portfolio);
        let quotes = quotes(ws, &targets, quote_seconds, &mut report.notes).await;
        report.quotes = quotes;
    }

    let timeline = timeline(ws, pages, deep, &mut report.notes).await;
    report.timeline = Some(timeline);

    report
}

async fn cash(ws: &mut WsSession) -> Result<usize> {
    let id = ws.subscribe(protocol::topic_cash()).await?;
    let answer = ws.answer(&id, Duration::from_secs(10)).await?;
    let _ = ws.unsubscribe(&id).await;
    let mut fields = BTreeMap::new();
    count_fields(&answer, &mut fields);
    Ok(fields.len())
}

async fn portfolio(ws: &mut WsSession) -> Result<PortfolioReport> {
    let id = ws.subscribe(protocol::topic_portfolio()).await?;
    let answer = ws.answer(&id, Duration::from_secs(15)).await?;
    let _ = ws.unsubscribe(&id).await;
    Ok(summarize_positions(&answer, "portfolio"))
}

async fn compact_portfolio(client: &mut TrClient, ws: &mut WsSession) -> Result<PortfolioReport> {
    let securities_account = client.securities_account_number().await?.ok_or_else(|| {
        crate::error::Error::Protocol(
            "the account settings carry no securities account number".to_owned(),
        )
    })?;
    let id = ws
        .subscribe(protocol::topic_compact_portfolio(&securities_account))
        .await?;
    let answer = ws.answer(&id, Duration::from_secs(15)).await?;
    let _ = ws.unsubscribe(&id).await;
    Ok(summarize_positions(&answer, "compactPortfolioByType"))
}

/// Counts what a positions answer contains, whatever its shape. Positions are
/// nested (`categories[].positions[]` for `compactPortfolioByType`), so the walk
/// descends until it meets an object that carries an instrument id.
fn summarize_positions(answer: &Value, topic: &str) -> PortfolioReport {
    let shape = describe_shape(answer);
    let mut positions = Vec::new();
    collect_positions(answer, &mut positions);

    let mut fields = BTreeMap::new();
    let mut isins = BTreeSet::new();
    for position in &positions {
        count_fields(position, &mut fields);
        if let Some(isin) = instrument_id(position) {
            isins.insert(isin);
        }
    }

    PortfolioReport {
        topic: topic.to_owned(),
        shape,
        positions: positions.len(),
        fields,
        instruments: isins.len(),
        isins: isins.into_iter().collect(),
    }
}

fn describe_shape(answer: &Value) -> String {
    match answer {
        Value::Object(map) => {
            if let Some((name, _)) = map.iter().find(|(_, value)| value.is_array()) {
                format!("object with {name}[]")
            } else {
                format!("object with {} field(s)", map.len())
            }
        }
        Value::Array(items) => format!("array of {} item(s)", items.len()),
        Value::Null => "empty answer".to_owned(),
        _ => "unexpected shape".to_owned(),
    }
}

fn collect_positions(value: &Value, out: &mut Vec<Value>) {
    match value {
        Value::Array(items) => {
            for item in items {
                collect_positions(item, out);
            }
        }
        Value::Object(map) => {
            if map.contains_key("instrumentId") || map.contains_key("isin") {
                out.push(value.clone());
                return;
            }
            for nested in map.values() {
                collect_positions(nested, out);
            }
        }
        _ => {}
    }
}

/// Reads up to `max_pages` pages, keeping what it got when a page fails.
///
/// `deep` ignores the 90-day goal and pages until the cursor runs out: that is
/// what tells a row limit (pagination stops) from a time window (the server
/// refuses older items). Without it the loop stops as soon as the goal is met,
/// which on a sparse account is the first page.
async fn timeline(
    ws: &mut WsSession,
    max_pages: usize,
    deep: bool,
    notes: &mut Vec<String>,
) -> TimelineReport {
    let mut report = TimelineReport {
        pages: 0,
        items: 0,
        cursor_source: "none".to_owned(),
        stopped: "not started".to_owned(),
        span_days: None,
        oldest: None,
        newest: None,
        timestamp_shape: "absent".to_owned(),
        event_types: BTreeMap::new(),
        fields: BTreeMap::new(),
        with_amount: 0,
        with_label: 0,
        with_timestamp: 0,
    };
    let mut after: Option<String> = None;
    let mut seen = BTreeSet::new();
    let mut oldest: Option<chrono::DateTime<chrono::FixedOffset>> = None;
    let mut newest: Option<chrono::DateTime<chrono::FixedOffset>> = None;

    for page in 1..=max_pages {
        let id = match ws
            .subscribe(protocol::topic_timeline(after.as_deref()))
            .await
        {
            Ok(id) => id,
            Err(err) => {
                notes.push(format!("the timeline subscription failed: {err}"));
                report.stopped = "subscription failed".to_owned();
                break;
            }
        };
        let answer = match ws.answer(&id, Duration::from_secs(20)).await {
            Ok(answer) => answer,
            Err(err) => {
                let _ = ws.unsubscribe(&id).await;
                notes.push(format!("timeline page {page} failed: {err}"));
                report.stopped = format!("page {page} failed");
                break;
            }
        };
        let _ = ws.unsubscribe(&id).await;

        let items = items_of(&answer);
        if items.is_empty() {
            report.stopped = "no more items".to_owned();
            break;
        }
        report.pages += 1;
        report.items += items.len();

        for item in &items {
            count_fields(item, &mut report.fields);
            if item.get("amount").is_some() {
                report.with_amount += 1;
            }
            if item.get("title").is_some() || item.get("subtitle").is_some() {
                report.with_label += 1;
            }
            if let Some(event_type) = item.get("eventType").and_then(Value::as_str) {
                *report.event_types.entry(event_type.to_owned()).or_insert(0) += 1;
            }
            if let Some(timestamp) = item.get("timestamp") {
                report.with_timestamp += 1;
                let (parsed, shape) = parse_timestamp(timestamp);
                if report.timestamp_shape == "absent" {
                    report.timestamp_shape = shape;
                }
                if let Some(parsed) = parsed {
                    oldest = Some(oldest.map_or(parsed, |current| current.min(parsed)));
                    newest = Some(newest.map_or(parsed, |current| current.max(parsed)));
                }
            }
        }

        let (next, source) = next_cursor(&answer, &items);
        report.cursor_source = source.to_owned();
        let Some(next) = next else {
            report.stopped = "cursor exhausted".to_owned();
            break;
        };
        if !seen.insert(next.clone()) {
            report.stopped = "cursor repeated".to_owned();
            break;
        }
        after = Some(next);

        if !deep
            && let (Some(oldest), Some(newest)) = (oldest, newest)
            && (newest - oldest).num_days() >= HISTORY_DAYS
        {
            report.stopped = "90-day goal reached".to_owned();
            break;
        }
        if page == max_pages {
            report.stopped = "page limit reached".to_owned();
        }
    }

    if let (Some(oldest), Some(newest)) = (oldest, newest) {
        report.span_days = Some((newest - oldest).num_days());
        report.oldest = Some(oldest.to_rfc3339());
        report.newest = Some(newest.to_rfc3339());
    }
    report
}

async fn quotes(
    ws: &mut WsSession,
    isins: &[String],
    seconds: u64,
    notes: &mut Vec<String>,
) -> Vec<QuoteReport> {
    let mut reports = Vec::new();
    for (index, isin) in isins.iter().take(3).enumerate() {
        let target = index + 1;
        let Ok(id) = ws.subscribe(protocol::topic_ticker(isin, "LSX")).await else {
            notes.push(format!(
                "could not subscribe to a ticker for instrument {target}"
            ));
            continue;
        };
        let deadline = tokio::time::Instant::now() + Duration::from_secs(seconds);
        let mut frames = 0usize;
        let mut fields = BTreeMap::new();
        let mut field_types = BTreeMap::new();
        let mut has_numeric_price = false;
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                break;
            }
            match ws.try_next_event(remaining).await {
                Ok(Some(Event::Data {
                    subscription,
                    value,
                })) if subscription == id => {
                    frames += 1;
                    count_fields(&value, &mut fields);
                    note_types(&value, &mut field_types);
                    has_numeric_price |= has_price(&value);
                }
                Ok(Some(Event::Complete { subscription })) if subscription == id => break,
                Ok(Some(Event::Failed {
                    subscription,
                    detail,
                })) if subscription == id => {
                    notes.push(format!(
                        "the quote stream for instrument {target} failed: {detail}"
                    ));
                    break;
                }
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(err) => {
                    notes.push(format!(
                        "the quote stream for instrument {target} stopped: {err}"
                    ));
                    break;
                }
            }
        }
        let _ = ws.unsubscribe(&id).await;
        reports.push(QuoteReport {
            target,
            frames,
            fields,
            field_types,
            has_numeric_price,
        });
    }
    reports
}

/// Reads a `timestamp`, which Trade Republic encodes as an epoch (often in
/// milliseconds) or an ISO-8601 string depending on the topic.
fn parse_timestamp(value: &Value) -> (Option<chrono::DateTime<chrono::FixedOffset>>, String) {
    match value {
        Value::Number(number) => {
            let Some(raw) = number.as_i64() else {
                return (None, "number (not an integer)".to_owned());
            };
            let (millis, shape) = if raw.abs() > 100_000_000_000 {
                (raw, "number (milliseconds)")
            } else {
                (raw * 1_000, "number (seconds)")
            };
            (
                chrono::DateTime::from_timestamp_millis(millis).map(|at| at.fixed_offset()),
                shape.to_owned(),
            )
        }
        Value::String(text) => {
            if let Ok(parsed) = chrono::DateTime::parse_from_rfc3339(text) {
                return (Some(parsed), "string (RFC 3339)".to_owned());
            }
            if !text.is_empty()
                && text.bytes().all(|byte| byte.is_ascii_digit())
                && let Ok(raw) = text.parse::<i64>()
            {
                let millis = if raw.abs() > 100_000_000_000 {
                    raw
                } else {
                    raw * 1_000
                };
                return (
                    chrono::DateTime::from_timestamp_millis(millis).map(|at| at.fixed_offset()),
                    "string (epoch)".to_owned(),
                );
            }
            if let Some(parsed) = parse_iso(text) {
                return (Some(parsed), "string (ISO-8601 variant)".to_owned());
            }
            // Nothing matched: report the *shape* (digits masked), never the date.
            (None, format!("string (pattern {})", mask(text)))
        }
        _ => (None, "unexpected".to_owned()),
    }
}

/// ISO-8601 variants chrono's RFC 3339 parser rejects (offset without a colon,
/// a space instead of `T`, no offset at all).
fn parse_iso(text: &str) -> Option<chrono::DateTime<chrono::FixedOffset>> {
    const WITH_OFFSET: &[&str] = &[
        "%Y-%m-%dT%H:%M:%S%.f%z",
        "%Y-%m-%d %H:%M:%S%.f%z",
        "%Y-%m-%dT%H:%M:%S%.f%:z",
    ];
    for format in WITH_OFFSET {
        if let Ok(parsed) = chrono::DateTime::parse_from_str(text, format) {
            return Some(parsed);
        }
    }
    const WITHOUT_OFFSET: &[&str] = &["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%d %H:%M:%S%.f"];
    for format in WITHOUT_OFFSET {
        if let Ok(parsed) = chrono::NaiveDateTime::parse_from_str(text, format) {
            return Some(parsed.and_utc().fixed_offset());
        }
    }
    None
}

/// Replaces digits with `9` and letters with `a`: the format of a value,
/// without the value.
fn mask(text: &str) -> String {
    text.chars()
        .map(|character| {
            if character.is_ascii_digit() {
                '9'
            } else if character.is_ascii_alphabetic() {
                'a'
            } else {
                character
            }
        })
        .collect()
}

/// `{"items": [...]}` as the frontend sees it, or a bare array.
fn items_of(answer: &Value) -> Vec<Value> {
    match answer {
        Value::Object(map) => map
            .get("items")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default(),
        Value::Array(items) => items.clone(),
        _ => Vec::new(),
    }
}

/// The cursor of the next page: `cursors.after` when present, else the last
/// item's `id`. Which one worked is part of the measurement.
fn next_cursor(answer: &Value, items: &[Value]) -> (Option<String>, &'static str) {
    if let Some(cursor) = answer
        .get("cursors")
        .and_then(|cursors| cursors.get("after"))
        .and_then(Value::as_str)
        .filter(|cursor| !cursor.is_empty())
    {
        return (Some(cursor.to_owned()), "cursors.after");
    }
    let last_id = items
        .last()
        .and_then(|item| item.get("id"))
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .map(str::to_owned);
    match last_id {
        Some(id) => (Some(id), "last item id"),
        None => (None, "none"),
    }
}

fn instrument_id(position: &Value) -> Option<String> {
    for key in ["instrumentId", "isin"] {
        if let Some(id) = position.get(key).and_then(Value::as_str)
            && !id.is_empty()
        {
            return Some(id.to_owned());
        }
    }
    None
}

fn count_fields(value: &Value, fields: &mut BTreeMap<String, usize>) {
    if let Value::Object(map) = value {
        for key in map.keys() {
            *fields.entry(key.clone()).or_insert(0) += 1;
        }
    }
}

fn has_price(value: &Value) -> bool {
    match value {
        Value::Object(map) => {
            map.iter().any(|(key, value)| {
                let key = key.to_ascii_lowercase();
                (key.contains("price") || key == "last" || key == "bid" || key == "ask")
                    && is_numeric(value)
            }) || map.values().any(has_price)
        }
        Value::Array(items) => items.iter().any(has_price),
        _ => false,
    }
}

/// A number, or a decimal string: Trade Republic sends prices as strings.
fn is_numeric(value: &Value) -> bool {
    match value {
        Value::Number(_) => true,
        Value::String(text) => {
            !text.trim().is_empty()
                && text.trim().chars().all(|character| {
                    character.is_ascii_digit() || matches!(character, '.' | ',' | '-')
                })
        }
        _ => false,
    }
}

/// Records the JSON type each top-level field carried.
fn note_types(value: &Value, types: &mut BTreeMap<String, String>) {
    let Value::Object(map) = value else { return };
    for (key, nested) in map {
        let name = type_name(nested);
        types
            .entry(key.clone())
            .and_modify(|existing| {
                if existing != &name {
                    *existing = format!("{existing}|{name}");
                }
            })
            .or_insert(name);
    }
}

fn type_name(value: &Value) -> String {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
    .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps_accept_epoch_and_rfc3339() {
        let (millis, shape) = parse_timestamp(&serde_json::json!(1_700_000_000_000i64));
        assert!(millis.is_some());
        assert_eq!(shape, "number (milliseconds)");

        let (rfc, shape) = parse_timestamp(&serde_json::json!("2026-11-30T10:00:00Z"));
        assert!(rfc.is_some());
        assert_eq!(shape, "string (RFC 3339)");
    }

    #[test]
    fn iso_variants_without_a_colon_parse() {
        assert!(parse_iso("2026-11-30T10:00:00.123+0000").is_some());
        assert!(parse_iso("2026-11-30 10:00:00").is_some());
        assert!(parse_iso("30/11/2026").is_none());
    }

    #[test]
    fn masking_hides_the_digits_of_a_date() {
        assert_eq!(mask("2026-11-30T10:00:00Z"), "9999-99-99a99:99:99a");
    }

    #[test]
    fn positions_are_found_inside_categories() {
        let answer = serde_json::json!({
            "categories": [{
                "categoryType": "STOCK",
                "positions": [{ "instrumentId": "US0000000001", "netSize": 1 }]
            }]
        });
        let report = summarize_positions(&answer, "compactPortfolioByType");
        assert_eq!(report.positions, 1);
        assert_eq!(report.instruments, 1);
        assert_eq!(report.shape, "object with categories[]");
    }
}
