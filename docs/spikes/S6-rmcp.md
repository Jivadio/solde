# S6 — rmcp + Axum feasibility study

*Task S6 of the V1 plan (issue #36). Status: **measured on 2026-12-01** with
`rmcp` 3.12.0, Rust 1.97.1 and OpenCode 2.4.3; the probe lives in
[`spikes/mcp-axum/`](../../spikes/mcp-axum/). No real account, no real token and
no bank data is involved: the tool answers `pong` and does nothing else.*

## 0. Verdict

| Criterion (issue #36) | Verdict | Evidence |
|---|---|---|
| MCP Streamable HTTP served from Axum | **Yes** | § 2.1 |
| One `ping` tool reachable from a real client | **Yes**, from OpenCode over stdio **and** Streamable HTTP | § 3 |
| Bearer token enforced in front of the protocol | **Yes**, 401 before the MCP service runs | § 2.2 |
| `Origin` allowlist enforced, opaque origins refused | **Yes**, 403; requests without `Origin` pass; browsers cannot reach the endpoint (no CORS) | § 2.3 |
| Same handler over stdio and HTTP | **Yes**, one `ServerHandler`, two transports | § 3 |
| No secret or special client needed | **Yes**, fake token only | § 5 |

**Bottom line: go.** `rmcp` mounts in Axum as a plain Tower service, a token gate
and an `Origin` check both sit comfortably in front of it, and the same server
works for local clients over stdio and hosted clients over Streamable HTTP. Two
things the spike does **not** prove, and which the product must decide before
M3b: authentication is a **bearer gate here, not OAuth** (§ 4.1), and
sessions live **in memory** in a single process (§ 4.2).

The issue named Claude Desktop; the check was run with **OpenCode**, a generic
MCP client, over both transports. The protocol is the same, so the result is
stronger than one desktop client: it shows that nothing in the design depends on
a vendor.

## 1. The question

The V1 plan exposes Solde to an assistant through MCP, with tools gated by
scopes and audit. Two risks are cheap to retire before building that layer:

1. does a Streamable HTTP MCP server fit inside Axum, next to the REST API, or
   does it need its own process and its own listener;
2. can a bearer token and an `Origin` check be enforced **before** any MCP
   traffic, without breaking non-browser clients.

A third, unstated risk turned out to matter as much: whether local clients
(stdio) and remote clients can share one handler, or whether the product would
need two implementations that drift apart.

## 2. What was measured

Environment: Windows 11, PowerShell, `curl` 8.22, Rust 1.97.1, `rmcp` 3.12.0
(spec `2026-07-28`, legacy lifecycle kept), Axum 0.8.9, OpenCode CLI 2.4.3.

### 2.1 Mounting the transport

`StreamableHttpService` is a Tower service. Mounting it on one path in Axum is
three lines and no custom codec:

```rust
Router::new().route_service(
    "/mcp",
    StreamableHttpService::new(
        || Ok(SpikeTools::new()),
        LocalSessionManager::default().into(),
        config,
    ),
)
```

Observed with raw `curl` against `127.0.0.1:8765/mcp`:

- `initialize` (no session header) → `200`, `content-type: text/event-stream`,
  a priming event, then the JSON-RPC result, and an `mcp-session-id` header;
- `tools/list` with that session and `MCP-Protocol-Version: 2025-11-25` → the
  `ping` tool with its JSON Schema input;
- `tools/call` `{"name":"ping","arguments":{"echo":"hello from curl"}}` →
  `"pong: hello from curl"`.

The negotiated revision was **2025-11-25** for that probe. `rmcp` 3.12 also
speaks `2026-07-28` (stateless, no session id) and falls back to the legacy
lifecycle for older revisions; the spike uses the defaults and did not pin a
revision.

`StreamableHttpServerConfig` already ships what a public deployment needs:
`allowed_hosts` (loopback by default, DNS-rebinding protection),
`allowed_origins`, a body-size cap, a cancellation token and a pluggable
`session_store`. One adjustment was needed: the spike accepts any loopback bind
(`127.0.0.2`, `[::1]`), so the `Host` allowlist is derived from `SPIKE_MCP_BIND`
instead of `rmcp`'s fixed loopback list, which would otherwise refuse a valid
bind with a plain-text `403 Forbidden: Host header is not allowed`.

### 2.2 Bearer token

An Axum middleware runs before the MCP service. Measured statuses:

| Request | Result |
|---|---|
| no `Authorization` | `401` + `WWW-Authenticate: Bearer` |
| `Authorization: Bearer wrong` | `401` |
| `Authorization: Basic <token>` | `401` |
| `Authorization: Bearer <token>` | reaches the protocol |

The token type is deliberately boring: not `Debug`, not `Display`, not `Clone`,
zeroized on drop, compared in constant time, and read from the environment only
(`SPIKE_MCP_TOKEN`). A rejected request never reaches `rmcp`, so no protocol
handler can be reached without the token.

`WWW-Authenticate` matters: it is what tells a client that the endpoint expects a
credential instead of silently failing.

### 2.3 `Origin`

Two independent behaviours had to be checked, and they differ:

| Request | Result |
|---|---|
| `Origin: https://evil.example`, valid token | `403` |
| `Origin: null` (opaque origin) | `403` |
| no `Origin` header, valid token | **accepted** |
| `Origin` on the allowlist | accepted |

The last two lines are the interesting ones.

- **A missing `Origin` is accepted.** `rmcp` documents this itself, and it is
  what real non-browser clients need: browsers always send `Origin`, CLIs and
  desktop apps do not.
- **OpenCode sends no `Origin` at all.** Proven by restarting the server with an
  allowlist containing only an unrelated origin
  (`SPIKE_MCP_ALLOWED_ORIGINS=http://only-this.example:443`): OpenCode still
  connected and still called `ping` successfully. A client that sent any other
  `Origin` would have received `403`.

Consequence for the product: an `Origin` allowlist stops a browser from driving a
self-hosted endpoint on behalf of another site, but it is **not** an
authentication mechanism, because a non-browser client bypasses it by omission.
The bearer token (or OAuth) is what authenticates.

A second limit was measured while pinning the behaviour: **browsers cannot reach
this endpoint at all**. A cross-origin call needs a CORS preflight (`OPTIONS
/mcp`), a preflight carries no `Authorization`, and the guard answers `401`
before routing; the spike also never emits an `Access-Control-Allow-*` header.
So on this probe the allowlist is **defence in depth for non-browser callers that
happen to send the header**, not a CORS policy. A product that wants browser
clients must answer the preflight for allowlisted origins, and that is a separate
piece of work.

The spike enforces the allowlist in its own middleware (typed 403 with a stable
`code`), and disables `rmcp`'s copy so there is exactly one policy. The same
allowlist could be passed to `StreamableHttpServerConfig::with_allowed_origins`
instead; then the refusal would come from `rmcp`, with its own status.

One rule to write down wherever the allowlist is configured: an entry **without a
port matches any port** (`scheme://host` behaves like `scheme://host:*`). `rmcp`
3.12 documents that rule for its own allowlist and marks it as deprecated: a
future release is meant to match only the scheme default port. An allowlist that
looks identical will not mean the same thing then.

The guard checks the bearer token **before** `Origin`, so an unauthenticated
caller cannot probe the allowlist through a 401-versus-403 difference. It also
requires exactly one `Origin` and one `Authorization` header: `HeaderMap::get`
returns the first value, so a doubled header would let a second, unvetted value
through.

### 2.4 Error shape

Two failure modes, and `rmcp` chooses sensibly:

- a **malformed tool argument** (`{"echo": 42}`) is answered as a **tool-level
  error**: `isError: true` with `failed to deserialize parameters: invalid type:
  integer ... expected a string`. The caller sees the reason.
- an **unknown tool** is a JSON-RPC error.

For the future `solde-mcp`: validation messages reach the assistant, which is
what makes a wrong call recoverable, while routing errors stay opaque.

## 3. OpenCode, over both transports

A throwaway OpenCode project (outside the repository) declared the same server
twice:

```jsonc
{
  "mcp": {
    "servers": {
      "solde-spike-stdio": {
        "type": "local",
        "command": ["<path>/target/debug/mcp-axum-spike.exe", "stdio"]
      },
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

| Client | Transport | `mcp list` | Tool call |
|---|---|---|---|
| OpenCode 2.4.3 | stdio | `connected` | `pong: from opencode stdio` |
| OpenCode 2.4.3 | Streamable HTTP | `connected` | `pong: from opencode http` |

`connected` means OpenCode completed the handshake **and** listed the tools; the
call itself was then made by the agent through Code Mode. Both went through the
same `SpikeTools` handler and the same `ping` implementation.

Two practical notes for whoever repeats this:

- stdio and stdout: the spike writes logs to **stderr** only. Anything logged to
  stdout corrupts the JSON-RPC framing and the client reports a protocol error
  with no useful message.
- on Windows, do not pass JSON-RPC bodies through PowerShell's native-command
  quoting; `--data-binary "@file"` is what made `curl` usable.

## 4. What this does not decide

### 4.1 Bearer is not OAuth

`rmcp` ships an `auth` feature (OAuth 2.0, client metadata documents, dynamic
client registration) and OpenCode supports OAuth for remote servers out of the
box. The spike proves only that a **token gate** can sit in front of the service.
The real design still has to choose: per-user API tokens in the style of the
REST API, OAuth with Solde as the authorization server, or both. Solde is
self-hosted; OAuth discovery needs a public issuer and TLS, which a home instance
does not always have.

### 4.2 Sessions are in memory

`LocalSessionManager` keeps sessions in the process. That is fine for one
instance. Anything with more than one replica, or a restart in the middle of a
conversation, needs `SessionStore` (the config field exists) or the stateless
`2026-07-28` path. Not measured here.

### 4.3 Scope, audit and untrusted text

Not touched by the spike. The product rules stand unchanged: every tool goes
through `visible_account_ids`, an account the viewer cannot see answers
`NotFound`, and text coming from a bank stays in clearly marked untrusted fields
of the MCP output.

### 4.4 One tool, no resources or prompts

The spike registers a tool only. Resources, prompts, sampling, tasks and
subscriptions exist in `rmcp` but were not exercised.

## 5. Reproducing it

```sh
cd spikes/mcp-axum
cargo test                     # 30 tests, no socket, no client install
SPIKE_MCP_TOKEN=spike-not-a-real-token cargo run -- http
```

No `--locked`: `spikes/**/Cargo.lock` is gitignored, so a fresh clone has no
lockfile and `--locked` would fail. Versions resolve at build time, as in
`spikes/trade-republic/`.

Then point a client at `http://127.0.0.1:8765/mcp` with
`Authorization: Bearer <the value of SPIKE_MCP_TOKEN>`, or at the binary with the
`stdio` argument. The README of the crate has the OpenCode snippets and the manual
`curl` checks.

The token is obviously fake and stays fake: the spike is not the place to hold a
credential, and its logs do not redact a token it should never receive.

## 6. What this changes in the plan

- The MCP server can live in the same Axum application as the REST API, behind
  one additional route, with no separate listener and no separate binary. M3b
  does not need a second process for HTTP clients.
- One `ServerHandler` covers stdio and Streamable HTTP; the stdio bridge is a
  transport choice, not a second implementation.
- The authentication decision (§ 4.1) is the real open question, and it is
  independent of the transport work: it can be settled after the tools exist,
  because the gate sits in the middleware, not in the handlers.
- A missing `Origin` must stay accepted, and the documentation must say that
  `Origin` is not authentication. This is a documentation bug waiting to happen
  if it is not written down next to the endpoint.
- Browser clients are a **separate decision**: they need preflight handling and
  CORS headers that this spike does not have. The `Origin` allowlist is worth
  keeping as defence in depth, but it does not make the endpoint browser-ready.
