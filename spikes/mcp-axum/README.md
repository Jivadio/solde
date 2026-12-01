# S6 spike — MCP over Streamable HTTP (rmcp + Axum)

Throwaway probe for the S6 feasibility spike (issue #36): can `rmcp` serve MCP
inside Axum over **Streamable HTTP**, behind a bearer token and an `Origin`
allowlist, and can the same server also run over **stdio** for local clients?

This crate is **not** a product feature. It lives outside the workspace (see
`exclude` in the root `Cargo.toml`), keeps its own lockfile, and CI never builds
it. The report is [`docs/spikes/S6-rmcp.md`](../../docs/spikes/S6-rmcp.md).

## What it exposes

One tool, `ping`, which answers `pong` and touches no data:

| Argument | Type     | Effect                        |
| -------- | -------- | ----------------------------- |
| `echo`   | `string` | Optional, returned with `pong` |

Nothing else. No account, no database, no credential, no network call out.

## Layout

| File             | Role                                                        |
| ---------------- | ----------------------------------------------------------- |
| `src/main.rs`    | mode selection (`stdio` or `http`), logging to stderr       |
| `src/config.rs`  | typed configuration: transport, bind, bearer token, origins |
| `src/tools.rs`   | the MCP handler and its single tool, transport-independent  |
| `src/server.rs`  | the Axum app: `/mcp` behind the bearer and `Origin` guard   |

## Build and test

```sh
cargo build                 # inside spikes/mcp-axum/
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --check
```

No `--locked` here on purpose: `.gitignore` keeps `spikes/**/Cargo.lock` out of the
repository, so a fresh clone has no lockfile to lock. Dependency versions are
resolved at build time, exactly like `spikes/trade-republic/`.

The tests cover the guard (missing/wrong/duplicated token, disallowed, opaque and
duplicated `Origin`, missing `Origin`, browser preflight, 404, bind-derived
`Host`) and the protocol itself (list the tool, call it, render a malformed
argument as a tool error) over an in-process transport, so no socket and no
client install is needed.

## Run

### stdio — local clients

```sh
cargo run -- stdio
```

stdout carries MCP framing and nothing else; logs go to stderr.

### Streamable HTTP — remote clients

```sh
SPIKE_MCP_TOKEN=spike-not-a-real-token cargo run -- http
# MCP Streamable HTTP endpoint listening bind=127.0.0.1:8765 path=/mcp
```

| Variable                    | Default                                    | Meaning                                            |
| --------------------------- | ------------------------------------------ | -------------------------------------------------- |
| `SPIKE_MCP_TOKEN`           | *(required)*                               | bearer token expected on `/mcp`                    |
| `SPIKE_MCP_BIND`            | `127.0.0.1:8765`                           | numeric loopback `IP:port` (no hostname)           |
| `SPIKE_MCP_ALLOWED_ORIGINS` | `http://localhost:*,http://127.0.0.1:*`    | comma-separated `Origin` allowlist                 |

`SPIKE_MCP_ALLOWED_ORIGINS` entries are `scheme://host:port`, `scheme://host:*`
for any port, or `scheme://host`, which also means **any port** — the rule `rmcp`
3.12 documents for its own allowlist, where it is marked deprecated. Write the
port explicitly when you mean one, e.g. `https://app.example.test:443`.

`SPIKE_MCP_BIND` takes a numeric IP (`127.0.0.2:8765`, `[::1]:8765`); a hostname
such as `localhost:8765` is refused. Hostnames are resolved by clients, not by
the spike.

`spike-not-a-real-token` is obviously fake on purpose. Never set a real
credential here: the spike has no secrets to protect and its logs are not
redacted for a token it should never hold.

## Point a client at it

### OpenCode, local (stdio)

```jsonc
{
  "$schema": "https://opencode.ai/config.json",
  "mcp": {
    "servers": {
      "solde-spike": {
        "type": "local",
        "command": ["<path>/spikes/mcp-axum/target/debug/mcp-axum-spike", "stdio"]
      }
    }
  }
}
```

### OpenCode, remote (Streamable HTTP)

```jsonc
{
  "$schema": "https://opencode.ai/config.json",
  "mcp": {
    "servers": {
      "solde-spike-http": {
        "type": "remote",
        "url": "http://127.0.0.1:8765/mcp",
        "oauth": false,
        "headers": { "Authorization": "Bearer {env:SPIKE_MCP_TOKEN}" }
      }
    }
  }
}
```

Export `SPIKE_MCP_TOKEN` before OpenCode reads the config; never paste the token
into the config file. OpenCode resolves `{env:...}` in its own process, so if its
background service was already running before you exported the variable, restart
it (`opencode service restart`) or the header resolves empty. If a client
negotiates the legacy MCP lifecycle and the probe times out, set
`"protocol": "legacy"` for that server.

### Any other client

Anything that speaks MCP over stdio or Streamable HTTP works: the endpoint is
one URL (`/mcp`), the tool list is plain `tools/list`, and no client-specific
extension is used. A transport-neutral check with the official inspector:

```sh
npx @modelcontextprotocol/inspector --cli \
  ./target/debug/mcp-axum-spike --method tools/list
```

### Manual HTTP checks

Export `SPIKE_MCP_TOKEN` first (see above); the examples never spell the token out,
so a credential-scanner has nothing to match.

```sh
# 401: no token
curl -sS -o /dev/null -w '%{http_code}\n' -X POST http://127.0.0.1:8765/mcp

# 403: token valid, Origin not on the allowlist
curl -sS -o /dev/null -w '%{http_code}\n' -X POST http://127.0.0.1:8765/mcp \
  -H "Authorization: Bearer $SPIKE_MCP_TOKEN" \
  -H 'Origin: https://evil.example'

# 404: the only endpoint is /mcp
curl -sS http://127.0.0.1:8765/anything

# 401: a browser preflight (no Authorization) never reaches the protocol
curl -sS -o /dev/null -w '%{http_code}\n' -X OPTIONS http://127.0.0.1:8765/mcp \
  -H 'Origin: http://localhost:5173' \
  -H 'Access-Control-Request-Method: POST'
```

## Deliberate limits

- **Loopback only.** The bind address is validated; a public address is refused.
  Hosting this behind a reverse proxy is out of scope for the spike.
- **No browser support.** A browser's CORS preflight (`OPTIONS /mcp`, which
  carries no `Authorization`) is answered `401`, and no `Access-Control-Allow-*`
  header is ever sent, so no web page can call the endpoint. The `Origin`
  allowlist only constrains requests that reach the guard: it is defence in
  depth, not authentication, and not a CORS policy.
- **Bearer, not OAuth.** `rmcp`'s `auth` feature implements OAuth; the spike only
  proves that a token gate can sit in front of the MCP service. The product
  decision (OAuth, API tokens, both) is not made here.
- **One tool.** No resources, prompts, sampling, tasks or subscriptions.
- **No persistence.** Sessions live in memory; the process is disposable.
