//! Throwaway S2 spike: Banque Populaire login, session replay, accounts and
//! 90 days of transactions, ending in a scrubbed report.
//!
//! Not shipped, not a connector: it uses the SDK clients for HTTP but is
//! allowed to talk to a terminal and to a login driver process. It keeps no
//! secret on disk and logs nothing sensitive (see `docs/spikes/S2-banque-populaire.md`).

pub mod driver;
pub mod replay;
pub mod report;
pub mod site;

use std::time::{Duration, Instant};

use chrono::NaiveDate;
use solde_connector_sdk::http::{HttpClient, HttpConfig};

use crate::driver::{Driver, DriverCommand, Prompter};
use crate::replay::{Replayer, SessionState};
use crate::report::{Report, collect, probe_session, step_token};
use crate::site::Site;

pub struct Options {
    pub region_code: String,
    pub days: i64,
    pub today: NaiveDate,
    /// Delays since login at which the SSO session is probed again.
    pub probes: Vec<Duration>,
}

/// Runs the whole spike and returns the report. Never returns a secret.
pub async fn run(
    site: &Site,
    command: &DriverCommand,
    prompter: &mut dyn Prompter,
    options: &Options,
) -> Report {
    let mut report = Report {
        spike: "S2-banque-populaire",
        ..Report::default()
    };
    report.login.region_code.clone_from(&options.region_code);
    let Some(label) = site::region_label(&options.region_code) else {
        report.login.error_code = Some("UNKNOWN_REGION".into());
        return report;
    };

    let login_start = Instant::now();
    let login = Driver::login(command, site, label, prompter, &mut report.login).await;
    report.login.login_ms = u64::try_from(login_start.elapsed().as_millis()).unwrap_or(u64::MAX);
    let state = match login {
        Ok(state) => state,
        Err(code) => {
            report.login.error_code = Some(code);
            return report;
        }
    };
    run_from_state(site, &state, options, report, &mut |_| {}).await
}

/// Everything after the login: replay chain, accounts, transactions, probes.
/// `on_update` sees the report after each stage (the web tool writes it out
/// so a long probe run can be read before it ends). Never returns a secret.
pub async fn run_from_state(
    site: &Site,
    state: &SessionState,
    options: &Options,
    mut report: Report,
    on_update: &mut dyn FnMut(&Report),
) -> Report {
    report.login.cookie_count = state.cookies.len();
    report.login.authorize_param_names = state.authorize_params.keys().cloned().collect();

    let http = match HttpClient::new(config(site)) {
        Ok(http) => http,
        Err(_) => {
            report.login.error_code = Some("HTTP_CLIENT".into());
            return report;
        }
    };
    let replayer = Replayer::new(site, http, state);
    let logged_in = Instant::now();
    if let Ok(token) = step_token(&mut report, &replayer, state).await {
        let _ = collect(&mut report, &replayer, &token, options.today, options.days).await;
    }
    on_update(&report);
    if options.probes.is_empty() {
        probe_session(&mut report, &replayer, state, &[], logged_in).await;
    }
    for delay in &options.probes {
        probe_session(&mut report, &replayer, state, &[*delay], logged_in).await;
        on_update(&report);
        if report
            .probes
            .last()
            .is_some_and(|p| p.outcome == "SESSION_EXPIRED")
        {
            break;
        }
    }
    report
}

fn config(site: &Site) -> HttpConfig {
    let config = HttpConfig::live().with_timeout(Duration::from_secs(25));
    if site.is_local() {
        config.with_plain_http()
    } else {
        config
    }
}

/// Today in UTC, from the system clock (the spike is not a connector: no SDK `Clock` rule).
pub fn today_utc() -> NaiveDate {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let days = i32::try_from(secs / 86_400).unwrap_or(0);
    NaiveDate::from_num_days_from_ce_opt(719_163 + days).unwrap_or(NaiveDate::MIN)
}
