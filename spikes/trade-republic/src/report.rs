// SPDX-License-Identifier: AGPL-3.0-or-later
//! Renders what the probe measured as a Markdown block to paste into
//! `docs/spikes/S1-trade-republic.md`.
//!
//! Counts, field names and date spans only: no label, no amount, no ISIN, no
//! price, no cookie. A field *name* is schema; its value is data.

use std::collections::BTreeMap;

use crate::client::Step;
use crate::probe::{HISTORY_DAYS, ProbeReport, QuoteReport};

/// Renders the login transcript (redacted).
pub fn render_steps(steps: &[Step]) -> String {
    let mut out = String::from("| Step | Status | Result |\n|---|---|---|\n");
    for step in steps {
        let status = step
            .status
            .map(|status| status.to_string())
            .unwrap_or_else(|| "-".to_owned());
        out.push_str(&format!(
            "| `{}` | {} | {} |\n",
            step.name,
            status,
            escape(&step.note)
        ));
    }
    out
}

/// Renders the probe results.
pub fn render(report: &ProbeReport) -> String {
    let mut out = String::new();

    out.push_str("#### Portfolio\n\n");
    match &report.portfolio {
        Some(portfolio) => {
            out.push_str(&format!("- topic: `{}`\n", portfolio.topic));
            out.push_str(&format!("- positions: {}\n", portfolio.positions));
            out.push_str(&format!("- answer shape: {}\n", portfolio.shape));
            out.push_str(&format!(
                "- distinct instruments: {}\n",
                portfolio.instruments
            ));
            out.push_str(&format!("- fields: {}\n", render_fields(&portfolio.fields)));
        }
        None => out.push_str("- not measured (see notes)\n"),
    }

    out.push_str("\n#### Timeline (`timelineTransactions`)\n\n");
    match &report.timeline {
        Some(timeline) => {
            out.push_str(&format!("- pages read: {}\n", timeline.pages));
            out.push_str(&format!("- items: {}\n", timeline.items));
            out.push_str(&format!("- next-page cursor: {}\n", timeline.cursor_source));
            out.push_str(&format!("- stopped because: {}\n", timeline.stopped));
            out.push_str(&format!(
                "- timestamp encoding: {}\n",
                timeline.timestamp_shape
            ));
            out.push_str(&format!(
                "- event types: {}\n",
                render_fields(&timeline.event_types)
            ));
            match timeline.span_days {
                Some(days) => out.push_str(&format!(
                    "- span: {} days {} (dates withheld)\n",
                    days,
                    if days >= HISTORY_DAYS {
                        "(reaches the 90-day goal)"
                    } else {
                        "(does NOT reach 90 days)"
                    }
                )),
                None => out.push_str("- span: unknown (no item carried a readable timestamp)\n"),
            }
            out.push_str(&format!(
                "- items with a timestamp: {}\n",
                timeline.with_timestamp
            ));
            out.push_str(&format!(
                "- items with an amount: {}\n",
                timeline.with_amount
            ));
            out.push_str(&format!(
                "- items with a title or subtitle: {}\n",
                timeline.with_label
            ));
            out.push_str(&format!("- fields: {}\n", render_fields(&timeline.fields)));
        }
        None => out.push_str("- not measured (see notes)\n"),
    }

    out.push_str("\n#### Quotes (`ticker`, LSX)\n\n");
    if report.quotes.is_empty() {
        out.push_str("- not measured (see notes)\n");
    } else {
        out.push_str("| Target | Frames | Numeric price | Fields |\n|---|---|---|---|\n");
        for quote in &report.quotes {
            out.push_str(&render_quote(quote));
        }
        out.push_str("\nField types (first frame):\n\n");
        for quote in &report.quotes {
            out.push_str(&format!(
                "- target {}: {}\n",
                quote.target,
                render_types(&quote.field_types)
            ));
        }
    }

    if !report.notes.is_empty() {
        out.push_str("\n#### Notes\n\n");
        for note in &report.notes {
            out.push_str(&format!("- {note}\n"));
        }
    }

    out
}

fn render_quote(quote: &QuoteReport) -> String {
    format!(
        "| {} | {} | {} | {} |\n",
        quote.target,
        quote.frames,
        if quote.has_numeric_price { "yes" } else { "no" },
        render_fields(&quote.fields)
    )
}

/// `name (count)`, most frequent first, capped so a long schema stays readable.
fn render_fields(fields: &BTreeMap<String, usize>) -> String {
    const LIMIT: usize = 24;
    if fields.is_empty() {
        return "none".to_owned();
    }
    let mut entries: Vec<(&String, &usize)> = fields.iter().collect();
    entries.sort_by(|left, right| right.1.cmp(left.1).then_with(|| left.0.cmp(right.0)));
    let shown = entries
        .iter()
        .take(LIMIT)
        .map(|(name, count)| format!("`{name}` ({count})"))
        .collect::<Vec<_>>()
        .join(", ");
    if entries.len() > LIMIT {
        format!("{shown}, and {} more", entries.len() - LIMIT)
    } else {
        shown
    }
}

/// `name: type`, alphabetically, for the quote payloads.
fn render_types(types: &BTreeMap<String, String>) -> String {
    if types.is_empty() {
        return "none".to_owned();
    }
    types
        .iter()
        .map(|(name, kind)| format!("`{name}`: {kind}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Keeps a table cell on one line and neutralizes the pipe character.
fn escape(text: &str) -> String {
    text.replace('|', "\\|").replace('\n', " ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fields_are_sorted_by_count_then_name() {
        let mut fields = BTreeMap::new();
        fields.insert("b".to_owned(), 1);
        fields.insert("a".to_owned(), 2);
        assert_eq!(render_fields(&fields), "`a` (2), `b` (1)");
    }

    #[test]
    fn an_empty_report_says_so() {
        let rendered = render(&ProbeReport::default());
        assert!(rendered.contains("not measured"));
    }
}
