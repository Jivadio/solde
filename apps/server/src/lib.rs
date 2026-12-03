// SPDX-License-Identifier: AGPL-3.0-or-later
//! Solde server: wires the API, MCP and sync layers into one binary.
//!
//! It serves `GET /healthz`, the REST API under `/api/v1` and the web app
//! (see [`web`]).

use std::backtrace::Backtrace;
use std::io::{Read as _, Write as _};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Context as _;
use axum::{Json, Router, routing::get};
use serde::Serialize;
use solde_api::{ApiConfig, SetupCode, SyncBackend, TrustedProxies};
use solde_services::Store;
use solde_sync::MasterKey;

// Linked now so the dependency rules apply to the real binary; used once
// the MCP layer has content.
use solde_mcp as _;

pub mod web;

pub use web::WebAssets;

/// Server version, reported by `/healthz`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Body of `GET /healthz`.
#[derive(Debug, Serialize)]
pub struct Health {
    /// Always `"ok"` when the process can serve requests.
    pub status: &'static str,
    /// Server version.
    pub version: &'static str,
}

async fn healthz() -> Json<Health> {
    Json(Health {
        status: "ok",
        version: VERSION,
    })
}

/// Builds the HTTP router: `/healthz`, the API, and the web app for every
/// other path. Unknown `/api` paths answer the API's JSON 404, never the
/// web app. `sync` is the sync engine the bank connection routes reach
/// through its facade (`None`: they answer `503 sync_unavailable`). Fails if
/// the API cannot start (its password hasher).
pub fn app(
    store: Arc<dyn Store>,
    api: ApiConfig,
    web: WebAssets,
    sync: Option<Arc<dyn SyncBackend>>,
) -> Result<Router, solde_api::InitError> {
    let api = match sync {
        Some(sync) => solde_api::router_with_sync(store, api, sync)?,
        None => solde_api::router(store, api)?,
    };
    Ok(Router::new()
        .route("/healthz", get(healthz))
        .merge(api)
        .fallback(web.into_fallback()))
}

/// Settings read from the environment.
pub struct Config {
    /// `SOLDE_LISTEN_ADDR`, default `0.0.0.0:8080`.
    pub listen_addr: SocketAddr,
    /// `SOLDE_DATABASE_URL`: `postgres://...` or `sqlite://...`. Never
    /// logged (it may hold a password).
    pub database_url: String,
    /// `SOLDE_MASTER_KEY_FILE`.
    pub master_key_file: Option<PathBuf>,
    /// `SOLDE_WEB_DIR`: the built web app (`apps/web/dist`). Unset, the
    /// server answers `/` with a placeholder page.
    pub web_dir: Option<PathBuf>,
    /// `SOLDE_PUBLIC_URL`: the instance's public URL, used for bank consent
    /// callbacks. Unset, redirect-based consent is unavailable.
    pub public_url: Option<String>,
    /// `SOLDE_INSECURE_COOKIES` and `SOLDE_TRUSTED_PROXIES`. The setup
    /// code is added at startup, see [`setup_code`].
    pub api: ApiConfig,
}

/// How to provide a master key, shown when none is available.
pub const NO_KEY_HELP: &str = "no master key: set SOLDE_MASTER_KEY_FILE to a file holding 32 \
     random bytes in base64, e.g. `head -c 32 /dev/urandom | base64 > master.key` \
     (with Docker Compose the `keygen` service creates it). Keep a copy somewhere \
     safe: without it, saved bank credentials cannot be decrypted";

impl Config {
    /// Reads the settings from the process environment.
    pub fn from_env() -> anyhow::Result<Self> {
        Self::from_vars(|name| std::env::var(name).ok())
    }

    /// Reads the settings through `var` (the environment, or a test map).
    pub fn from_vars(var: impl Fn(&str) -> Option<String>) -> anyhow::Result<Self> {
        let listen_addr = listen_addr_from_vars(&var)?;
        let database_url = var("SOLDE_DATABASE_URL")
            .filter(|url| !url.trim().is_empty())
            .context(
                "SOLDE_DATABASE_URL is not set: use postgres://user:password@host:5432/solde \
                 or sqlite:///path/to/solde.db",
            )?;
        let master_key_file = var("SOLDE_MASTER_KEY_FILE")
            .filter(|path| !path.trim().is_empty())
            .map(PathBuf::from);
        let web_dir = var("SOLDE_WEB_DIR")
            .filter(|path| !path.trim().is_empty())
            .map(PathBuf::from);
        let insecure_cookies = match var("SOLDE_INSECURE_COOKIES")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "" | "0" | "false" | "no" => false,
            "1" | "true" | "yes" => true,
            _ => anyhow::bail!("SOLDE_INSECURE_COOKIES must be 1 or 0"),
        };
        let trusted_proxies = TrustedProxies::parse(
            &var("SOLDE_TRUSTED_PROXIES").unwrap_or_default(),
        )
        .context("SOLDE_TRUSTED_PROXIES must be a comma-separated list of IPs or CIDR ranges")?;
        let public_url = var("SOLDE_PUBLIC_URL")
            .map(|url| url.trim().to_owned())
            .filter(|url| !url.is_empty());
        if let Some(url) = &public_url {
            let https = url.starts_with("https://");
            let local_http = insecure_cookies && url.starts_with("http://");
            anyhow::ensure!(
                https || local_http,
                "SOLDE_PUBLIC_URL must be an https:// URL \
                 (http:// is accepted only with SOLDE_INSECURE_COOKIES=1)"
            );
            anyhow::ensure!(
                !url.contains(['?', '#']),
                "SOLDE_PUBLIC_URL must not contain a query string or a fragment"
            );
            let origin = url.split_once("://").map_or("", |(_, rest)| rest);
            anyhow::ensure!(
                !origin.is_empty() && !origin.contains(['/', '@']),
                "SOLDE_PUBLIC_URL must be an origin only: no path, trailing slash or user info"
            );
        } else {
            tracing::warn!("SOLDE_PUBLIC_URL is not set: bank consent redirects are unavailable");
        }
        Ok(Config {
            listen_addr,
            database_url,
            master_key_file,
            web_dir,
            public_url,
            api: ApiConfig {
                insecure_cookies,
                trusted_proxies,
                setup_code: None,
                consent: None,
            },
        })
    }
}

/// Reads `SOLDE_LISTEN_ADDR` through `var`, default `0.0.0.0:8080`.
pub fn listen_addr_from_vars(var: impl Fn(&str) -> Option<String>) -> anyhow::Result<SocketAddr> {
    var("SOLDE_LISTEN_ADDR")
        .unwrap_or_else(|| "0.0.0.0:8080".to_owned())
        .parse()
        .context("SOLDE_LISTEN_ADDR must be a socket address, e.g. 0.0.0.0:8080")
}

/// The address a local healthcheck connects to: the listen address, with
/// an unspecified IP (`0.0.0.0`, `::`) replaced by the loopback address.
/// Any other address (an IPv6 scope id included) is kept as is.
pub fn healthcheck_addr(listen: SocketAddr) -> SocketAddr {
    match listen {
        SocketAddr::V4(addr) if addr.ip().is_unspecified() => {
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), addr.port())
        }
        SocketAddr::V6(addr) if addr.ip().is_unspecified() => {
            SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), addr.port())
        }
        addr => addr,
    }
}

/// Sends `GET /healthz` to `addr` and succeeds on HTTP 200. The whole
/// probe (connecting, sending, reading the answer, however slowly the peer
/// answers) is bounded by one `timeout`. Used by the container healthcheck
/// (`solde-server healthcheck`): it needs no key and no database.
pub fn healthcheck(addr: SocketAddr, timeout: Duration) -> anyhow::Result<()> {
    let deadline = Instant::now() + timeout;
    // Time left before the deadline, or an error once it has passed (socket
    // timeouts must not be zero).
    let remaining = || {
        let left = deadline.saturating_duration_since(Instant::now());
        anyhow::ensure!(!left.is_zero(), "no answer from {addr} within {timeout:?}");
        Ok(left)
    };
    let mut stream = TcpStream::connect_timeout(&addr, remaining()?)
        .with_context(|| format!("cannot connect to {addr}"))?;
    stream
        .set_write_timeout(Some(remaining()?))
        .context("cannot set the socket timeout")?;
    stream
        .write_all(b"GET /healthz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .with_context(|| format!("cannot send the request to {addr}"))?;
    // The status line is all we need; a short read bounds the work.
    let mut head = Vec::with_capacity(64);
    let mut buf = [0_u8; 64];
    while !head.contains(&b'\n') && head.len() < 1024 {
        stream
            .set_read_timeout(Some(remaining()?))
            .context("cannot set the socket timeout")?;
        let n = stream
            .read(&mut buf)
            .with_context(|| format!("no answer from {addr} within {timeout:?}"))?;
        if n == 0 {
            break;
        }
        head.extend_from_slice(&buf[..n]);
    }
    let head = String::from_utf8_lossy(&head);
    let status_line = head.lines().next().unwrap_or_default();
    let status = status_line.split_whitespace().nth(1);
    anyhow::ensure!(
        status_line.starts_with("HTTP/") && status == Some("200"),
        "GET /healthz on {addr} answered {:?}, expected HTTP 200",
        status_line
    );
    Ok(())
}

/// The one-time setup code for a store that is not set up yet, logged once
/// at `warn` with instructions; `None` once the first admin exists.
///
/// This is the one secret the server ever logs, on purpose: it is the only
/// channel a self-hoster is sure to have, and the code is useless after
/// setup. It proves that whoever creates the household can read the
/// server's log, so a stranger who reaches a fresh instance first cannot
/// claim it.
pub async fn setup_code(store: &dyn Store) -> anyhow::Result<Option<SetupCode>> {
    if solde_services::is_bootstrapped(store)
        .await
        .context("cannot read whether the instance is set up")?
    {
        return Ok(None);
    }
    let code = SetupCode::generate().context("cannot generate the setup code")?;
    tracing::warn!(
        "first start: open the web app to create your household, with this one-time \
         setup code: {} (it stops working once setup is done; restarting the server \
         prints a new one)",
        code.expose()
    );
    Ok(Some(code))
}

/// Loads the web app from `SOLDE_WEB_DIR`, or the placeholder page when it
/// is not set.
pub fn load_web_assets(dir: Option<&PathBuf>) -> anyhow::Result<WebAssets> {
    match dir {
        Some(dir) => WebAssets::from_dir(dir),
        None => Ok(WebAssets::placeholder()),
    }
}

/// Loads the master key from `SOLDE_MASTER_KEY_FILE`, or explains how to
/// provide one. The error never contains key material.
pub fn load_master_key(path: Option<&PathBuf>) -> anyhow::Result<MasterKey> {
    let path = path.context(NO_KEY_HELP)?;
    MasterKey::from_file(path).with_context(|| {
        format!(
            "cannot load the master key from SOLDE_MASTER_KEY_FILE ({})",
            path.display()
        )
    })
}

/// Log targets that are always silenced, whatever `RUST_LOG` says: the
/// WebSocket library logs whole frames and handshake headers (bank tokens and
/// account data) at trace level, and `fmt().init()` forwards `log` records.
const SILENCED_TARGETS: &[&str] = &["tungstenite", "tokio_tungstenite"];

/// Whether `target` is one of [`SILENCED_TARGETS`] or one of their modules.
fn is_silenced(target: &str) -> bool {
    SILENCED_TARGETS.iter().any(|silenced| {
        target
            .strip_prefix(silenced)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with("::"))
    })
}

/// A global filter dropping [`SILENCED_TARGETS`] before any other filter
/// runs. It does not depend on `RUST_LOG`, so no directive (a more specific
/// target, a span or field directive) can turn those logs back on.
fn silenced_targets_filter<S>() -> impl tracing_subscriber::Layer<S>
where
    S: tracing::Subscriber,
{
    tracing_subscriber::filter::filter_fn(|metadata| !is_silenced(metadata.target()))
}

/// The log filter: `RUST_LOG`, default `info`.
fn log_filter(rust_log: Option<&str>) -> tracing_subscriber::EnvFilter {
    use tracing_subscriber::EnvFilter;

    rust_log
        .and_then(|v| EnvFilter::try_new(v).ok())
        .unwrap_or_else(|| EnvFilter::new("info"))
}

/// Initializes `tracing` (filter from `RUST_LOG`, default `info`, with
/// [`SILENCED_TARGETS`] always off; JSON output when `SOLDE_LOG_FORMAT=json`).
pub fn init_tracing() {
    use tracing_subscriber::fmt;
    use tracing_subscriber::layer::SubscriberExt;
    use tracing_subscriber::util::SubscriberInitExt;

    let rust_log = std::env::var("RUST_LOG").ok();
    let filter = log_filter(rust_log.as_deref());
    let json = std::env::var("SOLDE_LOG_FORMAT").is_ok_and(|v| v.eq_ignore_ascii_case("json"));
    let builder = fmt().with_env_filter(filter);
    if json {
        builder
            .json()
            .finish()
            .with(silenced_targets_filter())
            .init();
    } else {
        builder.finish().with(silenced_targets_filter()).init();
    }
}

/// Installs a panic hook that logs the panic location and a backtrace.
///
/// The panic **payload is deliberately not logged**: it may contain secrets or
/// financial data formatted by the panicking code.
pub fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        let location = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "<unknown>".to_owned());
        let backtrace = Backtrace::force_capture();
        tracing::error!(%location, %backtrace, "panic (payload redacted)");
    }));
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::sync::{Arc, Mutex};

    use tracing_subscriber::layer::SubscriberExt;

    use super::{is_silenced, log_filter, silenced_targets_filter};

    #[derive(Clone, Default)]
    struct Buffer(Arc<Mutex<Vec<u8>>>);

    impl io::Write for Buffer {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().expect("buffer").extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn websocket_library_logs_stay_off_even_at_trace() {
        // Each of these would turn the WebSocket library's trace logs on with
        // an `EnvFilter` alone: a global level, a more specific target, a
        // span directive and a field directive.
        for rust_log in [
            None,
            Some("trace"),
            Some("tungstenite=trace,trace"),
            Some("error,tungstenite::protocol=trace"),
            Some("error,tokio_tungstenite=trace,tungstenite::handshake::client=trace"),
            Some("error,[ws]=trace"),
            Some("error,[{conn}]=trace"),
        ] {
            let buffer = Buffer::default();
            let writer = buffer.clone();
            let subscriber = tracing_subscriber::fmt()
                .with_env_filter(log_filter(rust_log))
                .with_ansi(false)
                .with_writer(move || writer.clone())
                .finish()
                .with(silenced_targets_filter());
            tracing::subscriber::with_default(subscriber, || {
                tracing::error!(target: "solde_server", "kept");
                let span = tracing::error_span!(target: "solde_server", "ws", conn = 1);
                let _entered = span.enter();
                tracing::trace!(target: "tungstenite::protocol", "frame-from-the-bank");
                tracing::trace!(target: "tungstenite::handshake::client", "frame-from-the-bank");
                tracing::error!(target: "tungstenite", "frame-from-the-bank");
                tracing::trace!(target: "tokio_tungstenite", "frame-from-the-bank");
                tracing::trace!(target: "tokio_tungstenite::compat", "frame-from-the-bank");
                tracing::error!(target: "solde_server", "inside-the-span");
            });
            let logs = String::from_utf8(buffer.0.lock().expect("buffer").clone()).expect("UTF-8");
            assert!(logs.contains("kept"), "{rust_log:?}: {logs}");
            assert!(logs.contains("inside-the-span"), "{rust_log:?}: {logs}");
            assert!(
                !logs.contains("frame-from-the-bank"),
                "{rust_log:?}: {logs}"
            );
        }
    }

    #[test]
    fn only_the_websocket_library_targets_are_silenced() {
        for target in [
            "tungstenite",
            "tungstenite::protocol",
            "tokio_tungstenite",
            "tokio_tungstenite::compat",
        ] {
            assert!(is_silenced(target), "{target}");
        }
        for target in [
            "solde_server",
            "tungstenite_other",
            "my_tungstenite",
            "tokio",
        ] {
            assert!(!is_silenced(target), "{target}");
        }
    }

    fn vars(extra: &[(&str, &str)]) -> std::collections::HashMap<String, String> {
        let mut vars = std::collections::HashMap::from([(
            "SOLDE_DATABASE_URL".to_owned(),
            "sqlite::memory:".to_owned(),
        )]);
        for (name, value) in extra {
            vars.insert((*name).to_owned(), (*value).to_owned());
        }
        vars
    }

    fn config(extra: &[(&str, &str)]) -> anyhow::Result<super::Config> {
        let vars = vars(extra);
        super::Config::from_vars(|name| vars.get(name).cloned())
    }

    #[test]
    fn public_url_is_optional_and_must_be_https() {
        // Absent: consent redirects are unavailable, the server still starts.
        let absent = config(&[]).expect("no public URL");
        assert_eq!(absent.public_url, None);

        let https = config(&[("SOLDE_PUBLIC_URL", "https://solde.example.test")])
            .expect("https is accepted");
        assert_eq!(
            https.public_url.as_deref(),
            Some("https://solde.example.test")
        );

        assert!(config(&[("SOLDE_PUBLIC_URL", "nope")]).is_err());
        assert!(
            config(&[("SOLDE_PUBLIC_URL", "http://solde.example.test")]).is_err(),
            "plain HTTP is refused with secure cookies"
        );
        assert!(
            config(&[
                ("SOLDE_PUBLIC_URL", "http://solde.example.test"),
                ("SOLDE_INSECURE_COOKIES", "1"),
            ])
            .is_ok(),
            "local HTTP is accepted with insecure cookies"
        );
        assert!(
            config(&[("SOLDE_PUBLIC_URL", "https://solde.example.test/?a=1")]).is_err(),
            "no query string"
        );
        assert!(
            config(&[("SOLDE_PUBLIC_URL", "https://solde.example.test/#frag")]).is_err(),
            "no fragment"
        );
        assert!(
            config(&[("SOLDE_PUBLIC_URL", "https://solde.example.test/")]).is_err(),
            "no trailing slash: Caddy would read it as a path matcher"
        );
        assert!(
            config(&[("SOLDE_PUBLIC_URL", "https://solde.example.test/path")]).is_err(),
            "no path: callbacks are appended to the origin"
        );
        assert!(
            config(&[("SOLDE_PUBLIC_URL", "https://user@solde.example.test")]).is_err(),
            "no user info"
        );
    }
}
