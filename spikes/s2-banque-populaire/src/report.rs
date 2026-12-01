//! The scrubbed report: counters, shapes, durations and error codes only.
//!
//! No IBAN, no name, no label, no amount, no id, no URL, no token. Account
//! contracts appear as `family/sub` codes and an ordinal; key names are shape
//! (they are the bank's field names, not data).

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use chrono::NaiveDate;
use serde::Serialize;
use serde_json::Value;
use solde_connector_sdk::SecretString;

use crate::replay::{MAX_PAGES_PER_ACCOUNT, ReplayError, Replayer, SessionState, Token};

#[derive(Serialize, Default)]
pub struct Report {
    pub spike: &'static str,
    pub steps: Vec<Step>,
    pub login: LoginFacts,
    pub synthesis: SynthesisFacts,
    pub accounts: Vec<AccountFacts>,
    pub probes: Vec<Probe>,
    pub verdict: Verdict,
}

#[derive(Serialize, Default)]
pub struct LoginFacts {
    pub region_code: String,
    pub keypad_buttons: usize,
    pub positions_entered: usize,
    pub login_ms: u64,
    pub cookie_count: usize,
    pub authorize_param_names: Vec<String>,
    pub error_code: Option<String>,
}

#[derive(Serialize)]
pub struct Step {
    pub name: &'static str,
    pub ok: bool,
    pub ms: u64,
    pub code: Option<String>,
    pub token_lifetime_s: Option<u64>,
}

#[derive(Serialize, Default)]
pub struct SynthesisFacts {
    pub contract_count: usize,
    pub families: BTreeMap<String, usize>,
    pub without_pfm_id: usize,
    pub item_key_names: BTreeSet<String>,
}

#[derive(Serialize, Default)]
pub struct AccountFacts {
    pub ordinal: usize,
    pub family: String,
    pub pages: usize,
    pub rows: usize,
    pub rows_in_window: usize,
    pub oldest_age_days: Option<i64>,
    pub row_key_names: BTreeSet<String>,
    pub error_code: Option<String>,
    pub truncated_at_page_cap: bool,
}

#[derive(Serialize)]
pub struct Probe {
    pub after_s: u64,
    pub outcome: String,
    pub ms: u64,
}

#[derive(Serialize, Default)]
pub struct Verdict {
    pub accounts_listed: bool,
    pub transactions_read: bool,
    pub longest_ok_probe_s: u64,
    pub first_expired_probe_s: Option<u64>,
    pub note: &'static str,
}

fn ms(since: Instant) -> u64 {
    u64::try_from(since.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn keys(value: &Value) -> BTreeSet<String> {
    value
        .as_object()
        .map(|o| o.keys().cloned().collect())
        .unwrap_or_default()
}

/// Mints a token and records the step.
pub async fn step_token(
    report: &mut Report,
    replayer: &Replayer<'_>,
    state: &SessionState,
) -> Result<Token, ReplayError> {
    let start = Instant::now();
    let result = replayer.token(state).await;
    report.steps.push(Step {
        name: "replay_token",
        ok: result.is_ok(),
        ms: ms(start),
        code: result.as_ref().err().map(ReplayError::code),
        token_lifetime_s: result.as_ref().ok().map(|t| t.expires_in as u64),
    });
    result
}

/// Lists the accounts and reads `days` of transactions for each; fills the report.
pub async fn collect(
    report: &mut Report,
    replayer: &Replayer<'_>,
    token: &Token,
    today: NaiveDate,
    days: i64,
) -> Result<(), ReplayError> {
    let start = Instant::now();
    let synthesis = replayer.synthesis(token).await;
    report.steps.push(Step {
        name: "synthesis",
        ok: synthesis.is_ok(),
        ms: ms(start),
        code: synthesis.as_ref().err().map(ReplayError::code),
        token_lifetime_s: None,
    });
    let synthesis = synthesis?;
    let items = synthesis["items"]
        .as_array()
        .ok_or(ReplayError::FormatChanged("synthesis-items"))?;
    report.synthesis.contract_count = items.len();
    let mut feeds: Vec<(usize, String, SecretString)> = Vec::new();
    for (ordinal, item) in items.iter().enumerate() {
        report.synthesis.item_key_names.extend(keys(item));
        let ident = &item["identification"];
        let fam = ident["productFamilyPFM"]["code"].as_str().unwrap_or("?");
        let sub = ident["subProductFamilyPFM"]["code"].as_str().unwrap_or("-");
        let family = format!("{fam}/{sub}");
        *report.synthesis.families.entry(family.clone()).or_default() += 1;
        match &ident["contractPfmId"] {
            Value::Number(n) => feeds.push((ordinal, family, SecretString::new(n.to_string()))),
            Value::String(s) if !s.is_empty() => {
                feeds.push((ordinal, family, SecretString::new(s.clone())));
            }
            _ => report.synthesis.without_pfm_id += 1,
        }
    }

    let since = today - chrono::Duration::days(days);
    for (ordinal, family, id) in feeds {
        let mut facts = AccountFacts {
            ordinal,
            family,
            ..AccountFacts::default()
        };
        let started = Instant::now();
        let outcome = read_account(replayer, token, id.expose(), since, today, &mut facts).await;
        if let Err(e) = outcome {
            facts.error_code = Some(e.code());
        }
        report.steps.push(Step {
            name: "transactions",
            ok: facts.error_code.is_none(),
            ms: ms(started),
            code: facts.error_code.clone(),
            token_lifetime_s: None,
        });
        report.accounts.push(facts);
    }
    report.verdict.accounts_listed = report.synthesis.contract_count > 0;
    report.verdict.transactions_read = report
        .accounts
        .iter()
        .any(|a| a.error_code.is_none() && a.rows > 0);
    Ok(())
}

async fn read_account(
    replayer: &Replayer<'_>,
    token: &Token,
    id: &str,
    since: NaiveDate,
    today: NaiveDate,
    facts: &mut AccountFacts,
) -> Result<(), ReplayError> {
    let mut page_token: Option<String> = None;
    for _ in 0..MAX_PAGES_PER_ACCOUNT {
        let page = replayer
            .transactions_page(token, id, page_token.as_deref())
            .await?;
        let rows = page["data"]
            .as_array()
            .ok_or(ReplayError::FormatChanged("transactions-data"))?;
        facts.pages += 1;
        let mut stop = false;
        for row in rows {
            facts.rows += 1;
            facts.row_key_names.extend(keys(row));
            let date = row["parsedData"]["accountingDate"]
                .as_str()
                .and_then(|s| NaiveDate::parse_from_str(s.get(..10).unwrap_or(s), "%Y-%m-%d").ok());
            if let Some(d) = date {
                let age = (today - d).num_days();
                facts.oldest_age_days = Some(facts.oldest_age_days.map_or(age, |o| o.max(age)));
                if d >= since {
                    facts.rows_in_window += 1;
                } else {
                    stop = true;
                }
            }
        }
        page_token = page["meta"]["nextPageToken"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        if stop || page_token.is_none() {
            return Ok(());
        }
    }
    facts.truncated_at_page_cap = true;
    Ok(())
}

/// Replays the chain after each delay (minutes since login) and records whether
/// the SSO session is still accepted. Nothing interactive can happen here: only
/// plain HTTP, so an expired session ends the run and never asks the user again.
pub async fn probe_session(
    report: &mut Report,
    replayer: &Replayer<'_>,
    state: &SessionState,
    delays: &[Duration],
    started: Instant,
) {
    for delay in delays {
        let wake = started + *delay;
        tokio::time::sleep_until(wake.into()).await;
        let t = Instant::now();
        let outcome = match replayer.token(state).await {
            Ok(token) => match replayer.synthesis(&token).await {
                Ok(_) => "ok".to_owned(),
                Err(e) => format!("token-ok-data-{}", e.code()),
            },
            Err(e) => e.code(),
        };
        let expired = outcome == "SESSION_EXPIRED";
        report.probes.push(Probe {
            after_s: started.elapsed().as_secs(),
            outcome,
            ms: ms(t),
        });
        if expired {
            break;
        }
    }
    let ok = report.probes.iter().filter(|p| p.outcome == "ok");
    report.verdict.longest_ok_probe_s = ok.map(|p| p.after_s).max().unwrap_or(0);
    report.verdict.first_expired_probe_s = report
        .probes
        .iter()
        .find(|p| p.outcome == "SESSION_EXPIRED")
        .map(|p| p.after_s);
    report.verdict.note = "AC3 needs a probe at >= 86400 s answering ok, and at most one \
Secur'Pass per 90 days: the second part only a real multi-week use can prove.";
}
