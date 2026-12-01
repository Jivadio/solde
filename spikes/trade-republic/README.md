# Trade Republic spike (issue #34)

Throwaway probe for the go/no-go questions of the Trade Republic feasibility
study. It is **not** a connector: nothing here is shipped, `spikes/` is excluded
from the workspace (root `Cargo.toml`), so CI never builds it and `cargo build
--workspace` never sees it.

The deliverable of the spike is the report:
[`docs/spikes/S1-trade-republic.md`](../../docs/spikes/S1-trade-republic.md).

## What it answers

| Question | Command | Report section |
|---|---|---|
| Phone + PIN login, then 2FA | `login` | § 2.1, § 2.2 |
| Session reusable without an OTP | `reuse` | § 2.3 |
| Positions in the portfolio | `probe` | § 4 |
| 90 days of transactions | `probe` | § 4 |
| Quotes over the WebSocket | `probe` | § 4 |
| No captcha / anti-bot bypass needed | `login` (v2 path, no WAF token) | § 2.1 |

## Before the first run

This drives Trade Republic's **unofficial** web API through your own account:

- it can trigger a 2FA prompt on your phone, and Trade Republic may throttle or
  block an account it considers abusive — your call, on your account;
- you must be the one typing the second factor; the probe never stores it;
- the protocol facts it implements come from [pytr](https://github.com/pytr-org/pytr)
  (MIT), read on 2026-12-01. They are not contractual: if Trade Republic changes
  an endpoint, the probe fails with a status, it does not guess.

## Run it

```sh
cd spikes/trade-republic

# 1. Log in. The second factor is typed here, in the terminal.
export TR_PHONE='+33...'   # your number, Trade Republic's format
cargo run -- login         # asks for the PIN or password, without echoing it

# 2. Measure. Writes nothing to disk; prints a Markdown block.
cargo run -- probe

# 3. Later (same day, next day): is the session still usable without an OTP?
cargo run -- reuse
```

PowerShell:

```powershell
$env:TR_PHONE = '+33...'
cargo run -- login
```

Trade Republic takes the 4-digit PIN **or** the account password in the same
field. Prefer the prompt to `TR_PIN`: a password in an environment variable ends
up in the shell history and in the process listing, and PowerShell keeps every
command line in `ConsoleHost_history.txt`. `TR_PIN` still works when the probe
runs unattended, but then it is a secret on disk — delete the variable and the
history line afterwards.

Optional settings: `TR_LOCALE` (default `fr`), `TR_TIMEZONE` (default
`Europe/Paris`), `TR_STATE_DIR` (default `.state`), `TR_APP_VERSION` (the web
frontend build string, when Trade Republic starts rejecting the default).

`probe --pages N` reads at most `N` timeline pages (default 6, capped at 200);
`--quote-seconds N` observes each ticker for `N` seconds (default 10, capped at
120). `--deep` ignores the 90-day goal and pages until the cursor runs out,
which is what tells a **row** limit from a **time window**: the report's
`stopped because:` line says which one happened.

## What is stored, and where

`.state/session.json` holds the session cookies. It is a credential bundle:

- it is **gitignored** (`spikes/**/.state/`), like `recordings/raw/`;
- on Unix it is created `0600` inside a `.state/` directory kept `0700`, so
  only its owner can read it (on Windows both inherit the user profile's ACLs);
- it is never printed, and the report only says how many cookies there are and
  how old they are;
- delete it when the spike is over, and log out from Trade Republic's web app
  if you want the session gone server-side.

Nothing else is written. No fixture, no raw payload, no log file.

## Reproducibility

`spikes/**/Cargo.lock` is gitignored, so the probe's dependency versions are
**not pinned by the repository**: `cargo build` resolves them fresh. That is
deliberate for a throwaway probe (no lockfile churn, nothing for `cargo vet` to
review), and it is the price of keeping a throwaway crate out of the workspace.
If the probe is ever promoted into a real connector, it moves into the workspace
and takes the workspace lockfile.

## What it prints

Counts, field **names**, date spans, statuses. Never a label, an amount, an
ISIN, a price, a cookie, a phone number, a process id or a code. Check that
before pasting the output into the report: the block is meant to be pasted
verbatim into § 4.

## Code map

| File | Role |
|---|---|
| `src/main.rs` | CLI: `login`, `probe`, `reuse` |
| `src/config.rs` | settings and credentials, from the environment |
| `src/client.rs` | login flow, session refresh, WebSocket entry point |
| `src/protocol.rs` | endpoints, device descriptor, `sub`/delta framing (with unit tests) |
| `src/ws_live.rs` | the live `WsBackend` the SDK does not ship yet (`tokio-tungstenite`) |
| `src/ws_session.rs` | subscriptions, delta decoding, one answer per subscription |
| `src/probe.rs` | the three measurements |
| `src/report.rs` | the Markdown block |
| `src/interaction.rs` | the terminal `Interaction` the web app will implement later |
| `src/session.rs` | cookie jar and its state file |

It uses the real `solde-connector-sdk` (`HttpClient`, `LoginContext`,
`WsClient`, `ConnectorError`) on purpose: the spike measures the contract the
connector will use, including the `LoginContext::interactive` /
`triggers_sca()` rule, rather than a parallel implementation.

## Checks

```sh
cd spikes/trade-republic
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

No test touches the network: the unit tests cover the framing, the delta
decoding and the report rendering.
