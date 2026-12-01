// SPDX-License-Identifier: AGPL-3.0-or-later
//! Renders what the probe measured as Markdown blocks to paste into
//! `docs/spikes/S2-banque-populaire.md`.
//!
//! Counts, field names, protocol codes, durations and date spans only: no
//! amount, label, IBAN, id, name, cookie or token. A field *name* is schema;
//! its value is data.

use std::collections::BTreeMap;

use crate::client::Step;
use crate::data::{AccountReport, AmountTally, Synthesis};
use crate::login::{KeypadReport, Tokens};

/// The login transcript (redacted).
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

/// The token answer, without the token.
pub fn render_tokens(tokens: &Tokens) -> String {
    let mut out = String::from("#### Token\n\n");
    out.push_str(&format!(
        "- expires_in: {} s\n- refresh_token: {}\n",
        tokens.expires_in.as_deref().unwrap_or("absent"),
        if tokens.refresh_token {
            "present"
        } else {
            "absent"
        }
    ));
    match &tokens.claims {
        Some(claims) => {
            out.push_str(&format!("- id_token amr: [{}]\n", claims.amr.join(", ")));
            out.push_str(&format!(
                "- id_token acr: {}\n- id_token idpid: {}\n",
                claims.acr.as_deref().unwrap_or("absent"),
                claims.idpid.as_deref().unwrap_or("absent")
            ));
            if let Some(lifetime) = claims.lifetime_seconds {
                out.push_str(&format!("- id_token exp - iat: {lifetime} s\n"));
            }
        }
        None => out.push_str("- id_token: absent or unreadable\n"),
    }
    out
}

/// The keypad, as hashes: two runs tell whether each image is stable.
pub fn render_keypad(keypad: &KeypadReport) -> String {
    let mut out = String::from(
        "#### Keypad images (SHA-256 of the decoded PNG, in the order the bank sent them)\n\n",
    );
    for (index, hash) in keypad.hashes.iter().enumerate() {
        out.push_str(&format!("- key-{}: `{hash}`\n", index + 1));
    }
    let distinct: std::collections::BTreeSet<&String> = keypad.hashes.iter().collect();
    out.push_str(&format!(
        "\n{} keys, {} distinct images. Compare with another run: the same set of hashes \
         means each digit always has the same image (only the order changes).\n",
        keypad.hashes.len(),
        distinct.len()
    ));
    out
}

pub fn render_synthesis(synthesis: &Synthesis) -> String {
    let mut out = String::from("#### Accounts (`contract/v2/augmentedSynthesisViews`)\n\n");
    out.push_str(&format!(
        "- root fields: {}\n- contracts: {}\n- with a contractPfmId: {}\n\n",
        join(&synthesis.root_fields),
        synthesis.contracts.len(),
        synthesis
            .contracts
            .iter()
            .filter(|contract| contract.pfm_id.is_some())
            .count()
    ));
    out.push_str("| # | Family / type codes | contractPfmId | Cards | Amounts parsed / null / failed |\n|---|---|---|---|---|\n");
    for (index, contract) in synthesis.contracts.iter().enumerate() {
        out.push_str(&format!(
            "| {} | {} | {} | {} | {} |\n",
            index + 1,
            escape(&join(&contract.family)),
            if contract.pfm_id.is_some() {
                "yes"
            } else {
                "null"
            },
            contract.cards,
            tally(contract.amounts)
        ));
    }
    let mut fields: BTreeMap<String, usize> = BTreeMap::new();
    for contract in &synthesis.contracts {
        for field in &contract.fields {
            *fields.entry(field.clone()).or_default() += 1;
        }
    }
    out.push_str(&format!("\nContract fields: {}\n", counted(&fields)));
    out
}

pub fn render_account(index: usize, report: &AccountReport) -> String {
    let mut out = format!("#### Transactions, contract {index} (PFM `transactions`)\n\n");
    out.push_str(&format!(
        "- family / type codes: {}\n",
        join(&report.family)
    ));
    out.push_str(&format!(
        "- pages read: {} (of {} rows), rows: {}\n",
        report.pages,
        crate::data::PAGE_SIZE,
        report.rows
    ));
    out.push_str(&format!(
        "- X-Total-Count: {}\n",
        report
            .total_count
            .map(|total| total.to_string())
            .unwrap_or_else(|| "absent".to_owned())
    ));
    out.push_str(&format!("- stopped because: {}\n", report.stopped));
    out.push_str(&format!(
        "- tokens minted while paging: {}\n",
        report.token_mints
    ));
    match (report.span_days(), report.depth_days()) {
        (Some(span), Some(depth)) => out.push_str(&format!(
            "- span: {span} days between the oldest and newest row; the oldest row is {depth} days old (dates withheld)\n"
        )),
        _ => out.push_str("- span: unknown (no readable `date`)\n"),
    }
    out.push_str(&format!(
        "- amounts parsed into minor units: {}{}\n",
        tally(report.amounts),
        if report.amounts.failed == 0
            && report.amounts.null == 0
            && report.amounts.parsed == report.rows
        {
            " (all rows)"
        } else {
            " (NOT all rows)"
        }
    ));
    out.push_str(&format!(
        "- currencies: {}\n",
        report
            .currencies
            .iter()
            .cloned()
            .collect::<Vec<_>>()
            .join(", ")
    ));
    out.push_str(&format!("- rows under: `{}`\n", report.rows_key));
    out.push_str(&format!("- meta fields: {}\n", join(&report.meta_fields)));
    out.push_str(&format!("- row fields: {}\n", counted(&report.fields)));
    out.push_str(&format!(
        "- parsedData fields: {}\n",
        counted(&report.parsed_data_fields)
    ));
    out.push_str(&format!("- codes: {}\n", counted(&report.codes)));
    out
}

fn tally(tally: AmountTally) -> String {
    format!("{} / {} / {}", tally.parsed, tally.null, tally.failed)
}

fn join(items: &[String]) -> String {
    if items.is_empty() {
        "none".to_owned()
    } else {
        items.join(", ")
    }
}

/// `name (count)`, most frequent first, capped so a long schema stays readable.
fn counted(fields: &BTreeMap<String, usize>) -> String {
    const LIMIT: usize = 40;
    if fields.is_empty() {
        return "none".to_owned();
    }
    let mut entries: Vec<(&String, &usize)> = fields.iter().collect();
    entries.sort_by(|left, right| right.1.cmp(left.1).then_with(|| left.0.cmp(right.0)));
    let shown: Vec<String> = entries
        .iter()
        .take(LIMIT)
        .map(|(name, count)| format!("`{name}` ({count})"))
        .collect();
    let mut out = shown.join(", ");
    if entries.len() > LIMIT {
        out.push_str(&format!(", and {} more", entries.len() - LIMIT));
    }
    out
}

fn escape(text: &str) -> String {
    text.replace('|', "\\|").replace('\n', " ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_render_as_a_table() {
        let steps = vec![Step {
            name: "GET x".to_owned(),
            status: Some(200),
            note: "a | b".to_owned(),
        }];
        let out = render_steps(&steps);
        assert!(out.contains("| `GET x` | 200 | a \\| b |"));
    }

    #[test]
    fn the_keypad_block_counts_distinct_images() {
        let out = render_keypad(&KeypadReport {
            hashes: vec!["aa".to_owned(), "bb".to_owned(), "aa".to_owned()],
        });
        assert!(out.contains("3 keys, 2 distinct images"));
    }

    #[test]
    fn an_account_block_says_whether_every_amount_parsed() {
        let report = AccountReport {
            rows: 2,
            amounts: AmountTally {
                parsed: 2,
                null: 0,
                failed: 0,
            },
            stopped: "a short page".to_owned(),
            ..AccountReport::default()
        };
        assert!(render_account(1, &report).contains("(all rows)"));
    }
}
