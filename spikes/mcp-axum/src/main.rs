// SPDX-License-Identifier: AGPL-3.0-or-later
//! S6 feasibility probe: one MCP tool, served over stdio and Streamable HTTP.
//!
//! - `mcp-axum-spike stdio`: MCP on stdin/stdout, for a local client.
//! - `mcp-axum-spike http`: MCP on `http://127.0.0.1:8765/mcp`, guarded by a
//!   bearer token and an `Origin` allowlist.
//!
//! Logs always go to stderr, so stdout carries the protocol and nothing else.

mod config;
mod server;
mod tools;

use std::process::ExitCode;

use rmcp::ServiceExt as _;
use tools::SpikeTools;

use crate::config::{HttpConfig, ORIGINS_VAR, TOKEN_VAR, Transport};

const USAGE: &str = "\
usage: mcp-axum-spike <stdio | http>

  stdio   speak MCP on stdin/stdout (local clients: editors, CLIs)
  http    serve MCP over Streamable HTTP on SPIKE_MCP_BIND (default 127.0.0.1:8765)

http configuration (environment):
  SPIKE_MCP_TOKEN                 bearer token required on /mcp (mandatory)
  SPIKE_MCP_BIND                  numeric loopback IP:port (default 127.0.0.1:8765)
  SPIKE_MCP_ALLOWED_ORIGINS       comma-separated origins (default http://localhost:*,http://127.0.0.1:*)";

fn main() -> ExitCode {
    init_tracing();
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if matches!(args.as_slice(), [help] if help == "help" || help == "--help" || help == "-h") {
        println!("{USAGE}");
        return Ok(());
    }
    let transport =
        Transport::from_args(&args).map_err(|error| anyhow::anyhow!("{error}\n\n{USAGE}"))?;

    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| anyhow::anyhow!("cannot start the async runtime: {error}"))?
        .block_on(serve(transport))
}

async fn serve(transport: Transport) -> anyhow::Result<()> {
    match transport {
        Transport::Stdio => {
            tracing::info!("serving MCP over stdio");
            let service = SpikeTools::new()
                .serve(rmcp::transport::stdio())
                .await
                .map_err(|error| anyhow::anyhow!("cannot start the stdio server: {error}"))?;
            service
                .waiting()
                .await
                .map_err(|error| anyhow::anyhow!("stdio server failed: {error}"))?;
            Ok(())
        }
        Transport::Http => {
            let config = HttpConfig::from_vars(|name| std::env::var(name).ok())?;
            tracing::info!(
                token_var = TOKEN_VAR,
                origins_var = ORIGINS_VAR,
                "serving MCP over Streamable HTTP"
            );
            server::serve(config).await
        }
    }
}

/// Tracing goes to stderr in both modes: stdout belongs to the protocol.
fn init_tracing() {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_max_level(tracing::Level::INFO)
        .init();
}
