// SPDX-License-Identifier: AGPL-3.0-or-later
//! Trade Republic feasibility probe (issue #34).
//!
//! Throwaway code: it answers the spike's go/no-go questions on a real account
//! and then goes away. It is not a connector, it is not shipped, and CI never
//! builds it (the root `Cargo.toml` excludes `spikes/`).
//!
//! ```text
//! tr-spike login     # phone + PIN, then the second factor
//! tr-spike probe     # portfolio, 90 days of transactions, quotes
//! tr-spike reuse     # is the saved session still usable without an OTP?
//! ```
//!
//! See `README.md` next to this file and `docs/spikes/S1-trade-republic.md`.

mod client;
mod config;
mod error;
mod interaction;
mod probe;
mod protocol;
mod report;
mod session;
mod ws_live;
mod ws_session;

use std::process::ExitCode;

use client::TrClient;
use config::{Config, Credentials};
use error::{Error, Result};
use interaction::TerminalInteraction;

/// How many timeline pages one run may read by default.
const DEFAULT_PAGES: usize = 6;
/// Seconds a `ticker` subscription is observed by default.
const DEFAULT_QUOTE_SECONDS: u64 = 10;

enum Command {
    Login,
    Probe {
        pages: usize,
        quote_seconds: u64,
        deep: bool,
    },
    Reuse,
    Help,
}

#[tokio::main]
async fn main() -> ExitCode {
    // rustls 0.23 picks its crypto provider from the process, and
    // `tokio-tungstenite` compiles rustls without one: install it once.
    let _ = rustls::crypto::ring::default_provider().install_default();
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
        Command::Login => login().await,
        Command::Probe {
            pages,
            quote_seconds,
            deep,
        } => probe(pages, quote_seconds, deep).await,
        Command::Reuse => reuse().await,
        Command::Help => {
            println!("{USAGE}");
            Ok(())
        }
    }
}

const USAGE: &str = "\
Trade Republic feasibility probe (issue #34)

  tr-spike login                          phone + PIN, then the second factor
  tr-spike probe [--pages N] [--quote-seconds N] [--deep]
                                          portfolio, transactions, quotes
  tr-spike reuse                          is the saved session usable without an OTP?
  tr-spike help                           this text

`--deep` keeps paging the timeline past the 90-day goal, until the cursor runs
out: that is what tells a row limit from a time window.

Environment:
  TR_PHONE             your number, in Trade Republic's format
  TR_PIN               optional: the PIN or the account password. Unset, the
                       probe asks for it without echoing it — preferred, since
                       an environment variable leaks into shell history
  TR_LOCALE            Accept-Language and WebSocket locale (default fr)
  TR_TIMEZONE          IANA zone for the device descriptor (default Europe/Paris)
  TR_STATE_DIR         where session.json is kept (default .state, gitignored)
  TR_APP_VERSION       overrides the web frontend build version

Nothing this probe prints contains an amount, a label, an ISIN, a price, a
cookie or a phone number.";

async fn login() -> Result<()> {
    let config = Config::from_env();
    let credentials = Credentials::from_env()?;
    let mut client = TrClient::new(
        session::Session::default(),
        &config.locale,
        &config.timezone,
    )?;
    client
        .login(
            credentials.phone.expose(),
            credentials.pin.expose(),
            &TerminalInteraction,
        )
        .await?;
    client.session.save(&config.state_dir)?;

    println!("\n{}", report::render_steps(&client.steps));
    println!(
        "session saved to {} ({} cookies: {}, gitignored)",
        session::Session::path(&config.state_dir).display(),
        client.session.cookie_count(),
        client.session.cookie_names().join(", ")
    );
    println!("next: `tr-spike probe`");
    Ok(())
}

async fn probe(pages: usize, quote_seconds: u64, deep: bool) -> Result<()> {
    let config = Config::from_env();
    let mut client = open_saved_session(&config)?;

    let status = client.refresh().await?;
    if status != 200 {
        return Err(Error::Usage(format!(
            "the saved session no longer authenticates (status {status}): run `tr-spike login`"
        )));
    }

    // pytr reads the account settings before opening the WebSocket (its session
    // resume does it), and some topics appear to depend on that call.
    match client.securities_account_number().await {
        Ok(Some(_)) => println!("account settings read: a securities account is present"),
        Ok(None) => println!("account settings read: no securities account"),
        Err(err) => println!("account settings unavailable: {err}"),
    }
    println!(
        "session refreshed via {} ({} cookies: {})",
        client.refresh_method,
        client.session.cookie_count(),
        client.session.cookie_names().join(", ")
    );

    let mut websocket = client.connect().await?;
    let results = probe::run(&mut client, &mut websocket, pages, quote_seconds, deep).await;
    let _ = websocket.close().await;

    println!("\n{}", report::render(&results));
    println!("\nPaste the block above into docs/spikes/S1-trade-republic.md (§ 4), then fill § 0.");
    Ok(())
}

async fn reuse() -> Result<()> {
    let config = Config::from_env();
    let mut client = open_saved_session(&config)?;

    let age = client
        .session
        .age_hours()
        .map(|hours| format!("{hours} h"))
        .unwrap_or_else(|| "unknown".to_owned());
    println!(
        "saved session: {} cookies, {age} old",
        client.session.cookie_count()
    );

    let status = client.refresh().await?;
    println!("session refresh ({}) -> {status}", client.refresh_method);
    if status != 200 {
        println!("\nnot reusable: the session needs a fresh login");
        return Ok(());
    }

    let mut websocket = client.connect().await?;
    let results = probe::run(&mut client, &mut websocket, 0, 0, false).await;
    let _ = websocket.close().await;

    let portfolio = results
        .portfolio
        .as_ref()
        .map(|portfolio| format!("{} positions", portfolio.positions))
        .unwrap_or_else(|| "no portfolio answer".to_owned());
    println!("websocket + `portfolio` -> {portfolio}");

    let reusable = results.portfolio.is_some();
    println!(
        "\nunattended reuse without an OTP: {}",
        if reusable { "YES" } else { "NO" }
    );
    for note in &results.notes {
        println!("note: {note}");
    }
    Ok(())
}

fn open_saved_session(config: &Config) -> Result<TrClient> {
    let session = session::load_required(&config.state_dir)?;
    TrClient::new(session, &config.locale, &config.timezone)
}

fn command() -> Result<Command> {
    let mut args = std::env::args().skip(1);
    let Some(name) = args.next() else {
        return Ok(Command::Help);
    };
    let mut pages = DEFAULT_PAGES;
    let mut quote_seconds = DEFAULT_QUOTE_SECONDS;
    let mut deep = false;
    while let Some(flag) = args.next() {
        match flag.as_str() {
            "--pages" => {
                pages = number(&mut args, "--pages")?.clamp(1, 200) as usize;
            }
            "--quote-seconds" => {
                quote_seconds = number(&mut args, "--quote-seconds")?.clamp(1, 120);
            }
            "--deep" => deep = true,
            "--help" | "-h" => return Ok(Command::Help),
            other => {
                return Err(Error::Usage(format!(
                    "unknown argument {other} (try `tr-spike help`)"
                )));
            }
        }
    }
    match name.as_str() {
        "login" => Ok(Command::Login),
        "probe" => Ok(Command::Probe {
            pages,
            quote_seconds,
            deep,
        }),
        "reuse" => Ok(Command::Reuse),
        "help" => Ok(Command::Help),
        other => Err(Error::Usage(format!(
            "unknown command {other} (try `tr-spike help`)"
        ))),
    }
}

fn number(args: &mut impl Iterator<Item = String>, flag: &str) -> Result<u64> {
    let value = args
        .next()
        .ok_or_else(|| Error::Usage(format!("{flag} needs a value")))?;
    value
        .parse()
        .map_err(|_| Error::Usage(format!("{flag} needs a number, got {value}")))
}
