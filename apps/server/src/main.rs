// SPDX-License-Identifier: AGPL-3.0-or-later
//! Solde server binary.
//!
//! - `solde-server`: serve the API and the web app (configuration from the
//!   environment).
//! - `solde-server healthcheck`: exit 0 when the local server answers
//!   `GET /healthz` with 200, 1 otherwise (container healthcheck). It reads
//!   `SOLDE_LISTEN_ADDR` only: no key, no database.
//! - `solde-server connectors`: list the bank connectors this build ships,
//!   one per line. No key, no database: it answers what is in the image.
//! - `solde-server admin export-key`: print the master key to stdout, for
//!   a backup. The key is never printed or logged otherwise.

use std::io::Write as _;
use std::net::SocketAddr;
use std::process::ExitCode;

use anyhow::Context as _;
use solde_server::Config;

const USAGE: &str = "\
usage: solde-server [healthcheck | connectors | admin export-key]

  (no command)        serve the API and web app; configured by SOLDE_* environment variables
  healthcheck         exit 0 if the server on SOLDE_LISTEN_ADDR answers GET /healthz, 1 otherwise
  connectors          list the bank connectors this build ships (no key, no database)
  admin export-key    print the master key (SOLDE_MASTER_KEY_FILE) to stdout";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args.as_slice() {
        [] => serve(),
        ["healthcheck"] => healthcheck(),
        ["connectors"] => list_connectors(),
        ["admin", "export-key"] => export_key(),
        ["help" | "--help" | "-h"] => {
            println!("{USAGE}");
            Ok(())
        }
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err:#}");
            ExitCode::FAILURE
        }
    }
}

/// Probes the local server, for the container healthcheck. Loads no
/// secret: only `SOLDE_LISTEN_ADDR` is read.
fn healthcheck() -> anyhow::Result<()> {
    let listen = solde_server::listen_addr_from_vars(|name| std::env::var(name).ok())?;
    let addr = solde_server::healthcheck_addr(listen);
    // 3 s for the whole probe, under the image's HEALTHCHECK --timeout=5s.
    solde_server::healthcheck(addr, std::time::Duration::from_secs(3))?;
    println!("ok");
    Ok(())
}

/// Lists the bank connectors this build ships, one per line:
/// `id`, display name, stability and capabilities, tab-separated. Loads no
/// secret and opens no database, so it is safe to run in the image: it answers
/// "is the connector I want actually in here?".
fn list_connectors() -> anyhow::Result<()> {
    let mut stdout = std::io::stdout().lock();
    write_connectors(&mut stdout)?;
    stdout.flush().context("cannot write to stdout")?;
    Ok(())
}

fn write_connectors(out: &mut impl std::io::Write) -> std::io::Result<()> {
    use solde_sync::ConnectorSource as _;
    let mut manifests = solde_sync::RegistryConnectors::new().manifests();
    // The registry's order depends on build features; sort so the output is
    // stable and easy to grep.
    manifests.sort_by(|a, b| a.id.cmp(b.id));
    for manifest in manifests {
        let mut capabilities = Vec::new();
        if manifest.capabilities.accounts {
            capabilities.push("accounts");
        }
        if manifest.capabilities.transactions {
            capabilities.push("transactions");
        }
        if manifest.capabilities.positions {
            capabilities.push("positions");
        }
        if manifest.capabilities.quotes {
            capabilities.push("quotes");
        }
        // `Stability` has no `Display`; its variant name is the stable word
        // everyone else uses in the docs ("experimental", "stable").
        writeln!(
            out,
            "{}\t{}\t{}\t{}",
            manifest.id,
            manifest.display_name,
            format!("{:?}", manifest.stability).to_lowercase(),
            capabilities.join(",")
        )?;
    }
    Ok(())
}

/// Prints the key in its file form. Only when explicitly asked for.
fn export_key() -> anyhow::Result<()> {
    let path = std::env::var_os("SOLDE_MASTER_KEY_FILE").map(std::path::PathBuf::from);
    let key = solde_server::load_master_key(path.as_ref())?;
    let mut stdout = std::io::stdout().lock();
    writeln!(stdout, "{}", key.export_base64().as_str()).context("cannot write to stdout")?;
    stdout.flush().context("cannot write to stdout")?;
    Ok(())
}

fn serve() -> anyhow::Result<()> {
    solde_server::init_tracing();
    solde_server::install_panic_hook();

    let config = Config::from_env()?;
    // Refuse to start without a key, before touching the database. Held
    // for the whole run (the sync engine will own it from M3).
    let master_key = solde_server::load_master_key(config.master_key_file.as_ref())?;
    tracing::info!("master key loaded");
    let web = solde_server::load_web_assets(config.web_dir.as_ref())?;
    if config.web_dir.is_none() {
        tracing::warn!(
            "SOLDE_WEB_DIR is not set: serving a placeholder page instead of the web app"
        );
    }

    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("cannot start the async runtime")?
        .block_on(run(config, web, &master_key))?;
    drop(master_key);
    Ok(())
}

async fn run(
    mut config: Config,
    web: solde_server::WebAssets,
    master_key: &solde_sync::MasterKey,
) -> anyhow::Result<()> {
    if config.api.insecure_cookies {
        tracing::warn!(
            "SOLDE_INSECURE_COOKIES is set: the session cookie is sent over plain HTTP. \
             Use this only on a trusted local network, never on the internet"
        );
    }
    if !config.api.trusted_proxies.is_empty() {
        tracing::info!("X-Forwarded-For is trusted from SOLDE_TRUSTED_PROXIES only");
    }

    // Opening the store applies pending migrations and refuses a database
    // migrated by a newer Solde.
    let store = solde_services::connect(&config.database_url)
        .await
        .context("cannot open the database named by SOLDE_DATABASE_URL")?;
    tracing::info!(
        backend = ?store.backend(),
        schema = store.schema_version().await.context("cannot read the schema version")?,
        "database ready"
    );

    config.api.setup_code = solde_server::setup_code(&*store).await?;

    // The sync engine owns the master key. Only this process runs the
    // scheduler: a second replica would just contend on the same jobs, which
    // the one-active-job-per-connection rule already makes safe.
    let engine = std::sync::Arc::new(solde_sync::SyncEngine::new(
        store.clone(),
        master_key,
        1,
        std::sync::Arc::new(solde_sync::RegistryConnectors::new().with_browser_from_env()),
        solde_sync::SyncConfig {
            public_url: config.public_url.clone(),
            ..solde_sync::SyncConfig::default()
        },
    ));
    // The consent callback route answers a challenge the engine holds.
    let consent: std::sync::Arc<dyn solde_sync::ConsentCallback> = engine.clone();
    config.api.consent = Some(consent);
    // The API reaches the engine through the facade only.
    let sync: std::sync::Arc<dyn solde_api::SyncBackend> = engine.clone();
    let app = solde_server::app(store, config.api, web, Some(sync))?;
    let events = engine.events();
    let (stop_scheduler, stop_receiver) = tokio::sync::watch::channel(false);
    let scheduler =
        solde_sync::spawn_scheduler(engine, solde_sync::SCHEDULER_INTERVAL, stop_receiver);

    let listener = tokio::net::TcpListener::bind(config.listen_addr)
        .await
        .with_context(|| format!("cannot bind {}", config.listen_addr))?;
    tracing::info!(addr = %config.listen_addr, version = solde_server::VERSION, "listening");

    let served = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        shutdown_signal().await;
        // Open event streams would hold the graceful shutdown forever: end
        // them, so their connections close like any finished request.
        events.close();
    })
    .await;

    // Stop claiming new jobs; a running one finishes its atomic phase, and
    // any lease left behind expires on its own.
    let _ = stop_scheduler.send(true);
    let _ = scheduler.await;
    served.context("server error")?;
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        if let Err(err) = tokio::signal::ctrl_c().await {
            tracing::warn!(%err, "cannot listen for ctrl-c");
            std::future::pending::<()>().await;
        }
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut sig) => {
                sig.recv().await;
            }
            Err(err) => {
                tracing::warn!(%err, "cannot listen for SIGTERM");
                std::future::pending::<()>().await;
            }
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => {},
        () = terminate => {},
    }
    tracing::info!("shutting down");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_catalog_names_every_registered_connector() {
        let mut out = Vec::new();
        write_connectors(&mut out).expect("catalog");
        let text = String::from_utf8(out).expect("UTF-8");
        for id in ["banque-postale", "enable-banking", "trade-republic"] {
            assert!(
                text.lines()
                    .any(|line| line.starts_with(&format!("{id}\t"))),
                "{id} is missing from:\n{text}"
            );
        }
        assert!(
            text.contains("\tLa Banque Postale\texperimental\taccounts,transactions"),
            "{text}"
        );
        assert!(
            !text.contains("\tbanque-populaire\t"),
            "a connector that does not implement the trait is not offered"
        );
        assert!(
            text.lines().all(|line| line.split('\t').count() == 4),
            "every line is id, name, stability and capabilities:\n{text}"
        );
    }
}
