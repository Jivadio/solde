//! `s2-banque-populaire`: interactive, throwaway. See the crate docs.
//!
//! Usage: `s2-banque-populaire --region RIVES_DE_PARIS [--probe-minutes 5,60,1440]
//! [--days 90] [--driver spikes/s2-banque-populaire/driver/login.mjs] [--out report.json]`
//!
//! The identifier and the keypad answer are typed at a hidden prompt: there is
//! no argument and no environment variable for them.

use std::process::ExitCode;
use std::time::Duration;

use solde_spike_s2_banque_populaire::driver::{DriverCommand, TerminalPrompter, parse_state};
use solde_spike_s2_banque_populaire::report::Report;
use solde_spike_s2_banque_populaire::site::{REGIONS, Site};
use solde_spike_s2_banque_populaire::{Options, run, run_from_state};

fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .cloned()
}

/// Used by the web tool (`web/`): the browser login already happened there, the
/// session arrives as one JSON line on stdin, and the report is rewritten at
/// `--out` after each stage. Prints nothing.
async fn from_state(args: &[String]) -> ExitCode {
    let (Some(out), Some(region)) = (arg(args, "--out"), arg(args, "--region")) else {
        return ExitCode::from(2);
    };
    let mut line = String::new();
    if std::io::stdin().read_line(&mut line).is_err() {
        return ExitCode::FAILURE;
    }
    let mut report = Report {
        spike: "S2-banque-populaire",
        ..Report::default()
    };
    report.login.region_code.clone_from(&region);
    let state = match parse_state(&line) {
        Ok(state) => state,
        Err(code) => {
            report.login.error_code = Some(code);
            let _ = write_report(&out, &report);
            return ExitCode::FAILURE;
        }
    };
    drop(line);
    let options = Options {
        region_code: region,
        days: arg(args, "--days")
            .and_then(|d| d.parse().ok())
            .unwrap_or(90),
        today: solde_spike_s2_banque_populaire::today_utc(),
        probes: parse_probes(arg(args, "--probe-minutes")),
    };
    let report = run_from_state(&Site::real(), &state, &options, report, &mut |r| {
        let _ = write_report(&out, r);
    })
    .await;
    if write_report(&out, &report).is_ok() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn write_report(path: &str, report: &Report) -> std::io::Result<()> {
    let json = serde_json::to_string_pretty(report).map_err(std::io::Error::other)?;
    let tmp = format!("{path}.tmp");
    std::fs::write(&tmp, json)?;
    std::fs::rename(&tmp, path)
}

fn parse_probes(list: Option<String>) -> Vec<Duration> {
    list.map(|list| {
        list.split(',')
            .filter_map(|m| m.trim().parse::<u64>().ok())
            .map(|m| Duration::from_secs(m * 60))
            .collect()
    })
    .unwrap_or_default()
}

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--state-stdin") {
        return from_state(&args).await;
    }
    let Some(region) = arg(&args, "--region") else {
        eprintln!("--region is required, one of:");
        for (code, _) in REGIONS {
            eprintln!("  {code}");
        }
        return ExitCode::from(2);
    };
    let days = arg(&args, "--days")
        .and_then(|d| d.parse().ok())
        .unwrap_or(90);
    let probes = parse_probes(arg(&args, "--probe-minutes"));
    let driver = arg(&args, "--driver")
        .unwrap_or_else(|| "spikes/s2-banque-populaire/driver/login.mjs".to_owned());
    let out = arg(&args, "--out");

    let command = DriverCommand {
        program: "node".to_owned(),
        args: vec![driver],
    };
    let options = Options {
        region_code: region,
        days,
        today: solde_spike_s2_banque_populaire::today_utc(),
        probes,
    };
    let report = run(&Site::real(), &command, &mut TerminalPrompter, &options).await;
    let json = match serde_json::to_string_pretty(&report) {
        Ok(json) => json,
        Err(_) => return ExitCode::FAILURE,
    };
    match out {
        Some(path) => {
            if std::fs::write(&path, &json).is_err() {
                return ExitCode::FAILURE;
            }
            eprintln!("Scrubbed report written to {path}");
        }
        None => println!("{json}"),
    }
    if report.login.error_code.is_some() {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}
