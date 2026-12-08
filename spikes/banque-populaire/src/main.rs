// SPDX-License-Identifier: AGPL-3.0-or-later
//! Banque Populaire feasibility probe (issue #35).
//!
//! Throwaway code: it answers the spike's go/no-go questions on a real account
//! and then goes away. It is not a connector, it is not shipped, and CI never
//! builds it (the root `Cargo.toml` excludes `spikes/`).
//!
//! ```text
//! bp-spike login     # identifier, keypad positions, Sécur'Pass if asked
//! bp-spike probe     # accounts and transactions, from the saved session
//! bp-spike reuse     # is the saved session still usable without a credential?
//! bp-spike relogin   # password-only login on the trusted device, with a safety stop
//! bp-spike precheck  # what the first step announces; never sends a password
//! bp-spike report    # the three facts of the conditional go, from the journal
//! ```
//!
//! See `README.md` next to this file and `docs/spikes/S2-banque-populaire.md`.

mod client;
mod config;
mod data;
mod error;
mod interaction;
mod journal;
mod login;
mod protocol;
mod report;
mod session;

use std::process::ExitCode;

use serde_json::Value;
use solde_connector_sdk::http::HttpRequest;
use solde_connector_sdk::{CredentialSet, LoginContext};

use client::BpClient;
use config::Config;
use error::{Error, Result};
use interaction::TerminalInteraction;
use login::{Mode, Outcome, Silent};
use session::Session;

/// Pages read per account without `--deep`.
const DEFAULT_PAGES: usize = 4;
/// Pages read per account with `--deep` (10 000 rows).
const DEEP_PAGES: usize = 200;

enum Command {
    Login { new_device: bool },
    Probe { pages: usize, deep: bool },
    Reuse,
    Relogin,
    Precheck { new_device: bool },
    Report,
    Help,
}

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<()> {
    match command()? {
        Command::Login { new_device } => login_command(new_device).await,
        Command::Probe { pages, deep } => probe(pages, deep).await,
        Command::Reuse => reuse().await,
        Command::Relogin => relogin().await,
        Command::Precheck { new_device } => precheck(new_device).await,
        Command::Report => report_command(),
        Command::Help => {
            println!("{USAGE}");
            Ok(())
        }
    }
}

const USAGE: &str = "\
Banque Populaire feasibility probe (issue #35)

  bp-spike login [--new-device]   identifier, keypad positions, Sécur'Pass if asked
  bp-spike probe [--pages N] [--deep]
                                  accounts and transactions from the saved session
  bp-spike reuse                  is the saved session usable without a credential?
  bp-spike relogin                password-only login on the saved device; stops
                                  BEFORE the password if anything but a password
                                  is announced
  bp-spike precheck [--new-device]
                                  identifier only: records what the first step
                                  announces and the keypad hashes, then stops;
                                  never asks for positions, never sends a password
  bp-spike report                 the three facts of the conditional go (second
                                  factor announced before the password, keypad
                                  stability, device trust), from the journal
  bp-spike help                   this text

`login` keeps the saved device id (termId) unless --new-device is given.
`precheck` uses the saved device and cookies; with --new-device, a fresh
device id and an empty jar, and the saved session is left untouched.
`login`, `relogin` and `precheck` each add one entry to .state/journal.json:
time, factors, SCA signals, amr and keypad image hashes; never a password,
a position or an identifier.
`--deep` pages each account until the bank runs out of rows.

Environment:
  BP_LOGIN          your identifier. Unset, the probe asks for it (no echo).
                    `probe` and `reuse` use it, when set, as the login hint of
                    the silent sso transaction
  BP_CDETAB         regional bank code (default 10207)
  BP_STATE_DIR      where session.json and the keypad images go (default .state)
  BP_TYP_SRV        IAG typ_srv (default part)
  BP_BRAND          IAG enseigne (default BP)
  BP_CONTINUE_URL   as-ext redirect_uri (default the customer area)
  BP_PFM_PATH       PFM transactions path (default /bapi/pfm/user/v1.1/transactions)

The password is never asked: you type the POSITIONS of its digits on the
keypad images the probe saves. Nothing printed contains an amount, a label,
an IBAN, an id, a name, a cookie or a token.";

async fn login_command(new_device: bool) -> Result<()> {
    let config = Config::from_env()?;
    let previous = Session::load(&config.state_dir)?;
    let (term_id, fresh_device) = match previous.and_then(|session| session.term_id) {
        Some(term_id) if !new_device => (term_id, false),
        _ => (protocol::uuid_v4()?, true),
    };
    let session = Session {
        term_id: Some(term_id),
        ..Session::default()
    };
    let run = Run {
        command: journal::Command::Login,
        new_device: fresh_device,
        fresh_cookies: true,
    };
    drive(session, &config, Mode::Login, run).await
}

/// How a `login`, `relogin` or `precheck` run started, for the journal.
struct Run {
    command: journal::Command,
    new_device: bool,
    fresh_cookies: bool,
}

/// Asks for the identifier, drives the login in `mode`, records the run in
/// the journal and prints the result.
async fn drive(session: Session, config: &Config, mode: Mode, run: Run) -> Result<()> {
    let identifier = config::identifier()?;
    let mut client = BpClient::new(session)?;
    let context = LoginContext::interactive(
        &TerminalInteraction,
        CredentialSet::new().with("identifier", identifier.expose()),
    );
    let mut trace = login::LoginTrace::default();
    let outcome =
        login::interactive(&mut client, config, &identifier, &context, mode, &mut trace).await;
    record(config, &client, &run, &trace, &outcome);
    finish_login(client, config, outcome, trace.keypad).await
}

/// Appends the run to the journal. A journal that cannot be written is a
/// warning, never a reason to hide the run's own result.
fn record(
    config: &Config,
    client: &BpClient,
    run: &Run,
    trace: &login::LoginTrace,
    outcome: &Result<Outcome>,
) {
    let result = match outcome {
        Err(_) => journal::RunResult::Failed,
        Ok(Outcome::Prechecked) => journal::RunResult::Prechecked,
        Ok(Outcome::Stopped(_)) => journal::RunResult::Stopped,
        Ok(Outcome::LoggedIn(_)) => journal::RunResult::LoggedIn,
    };
    let ending = journal::Ending::of(result, trace);
    let amr = match outcome {
        Ok(Outcome::LoggedIn(tokens)) => tokens
            .claims
            .as_ref()
            .map(|claims| claims.amr.clone())
            .unwrap_or_default(),
        _ => Vec::new(),
    };
    if !trace.first_step_read && ending == journal::Ending::Failed {
        // Failed before the tree was reached (network, configuration,
        // routing): nothing the three facts can use.
        return;
    }
    let entry = journal::Entry::from_run(
        run.command,
        client.session.term_id.as_deref().unwrap_or_default(),
        run.new_device,
        run.fresh_cookies,
        trace,
        ending,
        amr,
    );
    match journal::Journal::append(&config.state_dir, entry) {
        Ok(()) => println!(
            "journal: one entry added to {} (`bp-spike report` reads it)",
            journal::Journal::path(&config.state_dir).display()
        ),
        Err(err) => eprintln!("warning: the journal was not written: {err}"),
    }
}

async fn relogin() -> Result<()> {
    let config = Config::from_env()?;
    let session = session::load_required(&config.state_dir)?;
    if session.term_id.is_none() {
        return Err(Error::Usage(
            "the saved session has no device id: run `bp-spike login` first".to_owned(),
        ));
    }
    println!(
        "reusing the saved device: termId present, {} cookie(s), login {} min ago",
        session.cookie_count(),
        session
            .age_minutes()
            .map(|minutes| minutes.to_string())
            .unwrap_or_else(|| "?".to_owned())
    );
    let run = Run {
        command: journal::Command::Relogin,
        new_device: false,
        fresh_cookies: false,
    };
    drive(session, &config, Mode::Relogin, run).await
}

/// Reads what the first step announces and the keypad, then stops: no
/// position is asked, no password is sent, the saved session is not changed.
async fn precheck(new_device: bool) -> Result<()> {
    let config = Config::from_env()?;
    let saved = Session::load(&config.state_dir)?;
    let session = match saved {
        Some(session) if !new_device && session.term_id.is_some() => {
            println!(
                "precheck on the saved device: termId present, {} cookie(s)",
                session.cookie_count()
            );
            session
        }
        _ if !new_device => {
            return Err(Error::Usage(
                "no saved device: run `bp-spike login` first, or `precheck --new-device`"
                    .to_owned(),
            ));
        }
        _ => {
            println!("precheck as a new device: fresh termId, empty cookie jar");
            Session {
                term_id: Some(protocol::uuid_v4()?),
                ..Session::default()
            }
        }
    };
    let run = Run {
        command: journal::Command::Precheck,
        new_device,
        fresh_cookies: new_device,
    };
    drive(session, &config, Mode::Precheck, run).await
}

fn report_command() -> Result<()> {
    let config = Config::from_env()?;
    let journal = journal::Journal::load(&config.state_dir)?;
    println!("{}", journal::render(&journal));
    println!("Paste the blocks above into docs/spikes/S2-banque-populaire.md (§ 4.5).");
    Ok(())
}

async fn finish_login(
    mut client: BpClient,
    config: &Config,
    outcome: Result<Outcome>,
    keypad: Option<login::KeypadReport>,
) -> Result<()> {
    let print_common = |client: &BpClient| {
        println!("\n{}", report::render_steps(&client.steps));
        if let Some(keypad) = &keypad {
            println!("{}", report::render_keypad(keypad));
        }
    };
    let outcome = match outcome {
        Ok(outcome) => outcome,
        Err(err) => {
            print_common(&client);
            return Err(err);
        }
    };
    match outcome {
        Outcome::Prechecked => {
            print_common(&client);
            println!("#### Precheck\n");
            println!("No keypad position was asked and no password was sent.");
            println!(
                "The first step is in the table above (`POST IAG /am/json/authenticate (start)`)."
            );
            println!("The saved session was left as it was.");
            Ok(())
        }
        Outcome::Stopped(reasons) => {
            print_common(&client);
            println!("#### Safety stop\n");
            println!("The password was NOT sent. The server announced:\n");
            for reason in &reasons {
                println!("- {reason}");
            }
            println!("\nThe saved session was left as it was.");
            Ok(())
        }
        Outcome::LoggedIn(tokens) => {
            let bank = login::bank_config(&mut client).await?;
            let term_id = client.session.term_id.clone().unwrap_or_default();
            login::last_connect(&mut client, &bank, &tokens, &term_id).await?;
            client.session.mark_logged_in();
            client.session.save(&config.state_dir)?;
            print_common(&client);
            println!("{}", report::render_tokens(&tokens));
            println!(
                "session saved to {} ({} cookies, termId, login time; gitignored, 0600)",
                Session::path(&config.state_dir).display(),
                client.session.cookie_count()
            );
            println!("cookies: {}", client.session.cookie_names().join(", "));
            println!("next: `bp-spike probe`, then `bp-spike reuse` later");
            Ok(())
        }
    }
}

async fn probe(pages: usize, deep: bool) -> Result<()> {
    let config = Config::from_env()?;
    let session = session::load_required(&config.state_dir)?;
    let mut client = BpClient::new(session)?;
    let hint = login_hint();

    let (bank, silent) = login::silent_token(&mut client, &config, &hint).await?;
    let mut tokens = match silent {
        Silent::Minted(tokens) => tokens,
        Silent::Refused(why) => {
            println!("\n{}", report::render_steps(&client.steps));
            return Err(Error::Usage(format!(
                "the saved session no longer mints a token ({why}): run `bp-spike login`"
            )));
        }
    };

    let url = client::url(&format!(
        "{}/contract/v2/augmentedSynthesisViews?{}",
        bank.auth_rs_url,
        data::SYNTHESIS_QUERY
    ))?;
    let response = client
        .send(
            HttpRequest::get(url)
                .bearer(tokens.access_token.expose())
                .header("accept", "application/hal+json, application/json"),
        )
        .await?;
    let status = response.status();
    client.note(
        "GET rs-ext bapi/contract/v2/augmentedSynthesisViews",
        Some(status),
        "accounts",
    );
    if !response.is_success() {
        println!("\n{}", report::render_steps(&client.steps));
        return Err(Error::Protocol(format!(
            "the synthesis answered status {status}"
        )));
    }
    let synthesis = data::analyse_synthesis(&response.json::<Value>()?);

    let max_pages = if deep { DEEP_PAGES } else { pages };
    let mut accounts = Vec::new();
    for (index, contract) in synthesis.contracts.iter().enumerate() {
        let Some(pfm_id) = &contract.pfm_id else {
            continue;
        };
        let mut account = data::AccountReport {
            family: contract.family.clone(),
            ..data::AccountReport::default()
        };
        let mut skip = 0;
        let mut retried = false;
        loop {
            if account.pages >= max_pages {
                account.stopped = format!(
                    "the page cap ({max_pages}) was reached{}",
                    if deep {
                        ""
                    } else {
                        ": run with --deep to go further"
                    }
                );
                break;
            }
            let query = format!(
                "businessType=UserProfile&include=Merchant&take={}&skip={skip}&orderBy=ByParsedData\
                 &parsedDataNameToOrderBy=accountingDate&includeSummary=true\
                 &useAndSearchForParsedData=false&accountIds={}",
                data::PAGE_SIZE,
                protocol::encode(pfm_id)
            );
            let url = client::url(&format!(
                "{}{}?{query}",
                bank.rs_ext_origin(),
                config.pfm_path
            ))?;
            let response = client
                .send(
                    HttpRequest::get(url)
                        .bearer(tokens.access_token.expose())
                        .header("accept", "application/json"),
                )
                .await?;
            let status = response.status();
            if status == 401 && !retried {
                // The token lives 269 s: mint another from the session.
                retried = true;
                match login::silent_token(&mut client, &config, &hint).await?.1 {
                    Silent::Minted(fresh) => {
                        tokens = fresh;
                        account.token_mints += 1;
                        continue;
                    }
                    Silent::Refused(why) => {
                        account.stopped = format!("401, and no new token: {why}");
                        break;
                    }
                }
            }
            retried = false;
            if !response.is_success() {
                account.stopped = format!("status {status} at skip={skip}");
                break;
            }
            if account.total_count.is_none() {
                account.total_count = response
                    .header("x-total-count")
                    .and_then(|total| total.trim().parse().ok());
            }
            let page = data::analyse_page(&response.json::<Value>()?);
            let rows = page.rows;
            account.absorb(page);
            skip += rows;
            if let Some(reason) = data::stop_reason(rows, account.total_count, account.rows) {
                account.stopped = reason;
                break;
            }
        }
        client.note(
            format!("GET rs-ext pfm transactions, contract {}", index + 1),
            None,
            format!("{} page(s), {} row(s)", account.pages, account.rows),
        );
        accounts.push((index + 1, account));
    }

    // The jar may hold refreshed cookies: keep them for `reuse`.
    client.session.save(&config.state_dir)?;

    println!("\n{}", report::render_steps(&client.steps));
    println!("{}", report::render_tokens(&tokens));
    println!("{}", report::render_synthesis(&synthesis));
    for (index, account) in &accounts {
        println!("{}", report::render_account(*index, account));
    }
    println!("Paste the blocks above into docs/spikes/S2-banque-populaire.md (§ 4).");
    Ok(())
}

async fn reuse() -> Result<()> {
    let config = Config::from_env()?;
    let session = session::load_required(&config.state_dir)?;
    let mut client = BpClient::new(session)?;
    println!(
        "saved session: login {} min ago, {} cookie(s), termId {}",
        client
            .session
            .age_minutes()
            .map(|minutes| minutes.to_string())
            .unwrap_or_else(|| "?".to_owned()),
        client.session.cookie_count(),
        if client.session.term_id.is_some() {
            "present"
        } else {
            "absent"
        }
    );

    let bank = login::bank_config(&mut client).await?;
    let info = login::session_info(&mut client, &bank, &config).await?;
    println!("IAG getSessionInfo -> {}", info.status);
    for (name, when) in &info.fields {
        println!("  {name}: {when}");
    }

    let (_, silent) = login::silent_token(&mut client, &config, &login_hint()).await?;
    println!("\n{}", report::render_steps(&client.steps));
    match silent {
        Silent::Minted(tokens) => {
            println!("{}", report::render_tokens(&tokens));
            println!("unattended reuse without any credential: YES");
            client.session.save(&config.state_dir)?;
        }
        Silent::Refused(why) => {
            println!("unattended reuse without any credential: NO ({why})");
        }
    }
    Ok(())
}

/// `BP_LOGIN` when set, else empty: never prompted by `probe` or `reuse`,
/// which must run without the user.
fn login_hint() -> String {
    std::env::var("BP_LOGIN")
        .map(|login| login.trim().to_owned())
        .unwrap_or_default()
}

fn command() -> Result<Command> {
    let mut args = std::env::args().skip(1);
    let Some(name) = args.next() else {
        return Ok(Command::Help);
    };
    let mut pages = DEFAULT_PAGES;
    let mut deep = false;
    let mut new_device = false;
    while let Some(flag) = args.next() {
        match flag.as_str() {
            "--pages" => {
                let value = args
                    .next()
                    .ok_or_else(|| Error::Usage("--pages needs a value".to_owned()))?;
                pages = value
                    .parse::<usize>()
                    .map_err(|_| Error::Usage(format!("--pages needs a number, got {value}")))?
                    .clamp(1, DEEP_PAGES);
            }
            "--deep" => deep = true,
            "--new-device" => new_device = true,
            "--help" | "-h" => return Ok(Command::Help),
            other => {
                return Err(Error::Usage(format!(
                    "unknown argument {other} (try `bp-spike help`)"
                )));
            }
        }
    }
    match name.as_str() {
        "login" => Ok(Command::Login { new_device }),
        "probe" => Ok(Command::Probe { pages, deep }),
        "reuse" => Ok(Command::Reuse),
        "relogin" => Ok(Command::Relogin),
        "precheck" => Ok(Command::Precheck { new_device }),
        "report" => Ok(Command::Report),
        "help" => Ok(Command::Help),
        other => Err(Error::Usage(format!(
            "unknown command {other} (try `bp-spike help`)"
        ))),
    }
}
