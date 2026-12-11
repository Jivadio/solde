# Solde

**Take back control of your finances.** A self-hosted personal finance app for your household: accounts, budgets, net worth and investments, all on your own machine, with an MCP server so your AI assistant can help too. Your data stays with you.

Solde **reads** your accounts and never moves money: no transfers, no payments. Its job is to show you, in three seconds, where you stand.

> **Early days, come build it with us!** The project has just started: the repository skeleton, CI, the connector SDK (with a fake demo bank), the household model, the PostgreSQL/SQLite storage layer, the household use cases (accounts, sharing, manual transactions, flat categories, internal transfer detection, recurring monthly budgets), the REST API behind them (sign-in, invitations, accounts, sharing, categories, budgets, and the bank connection routes) and the web app, with its Budgets, Categories and Banks pages, are in place, and you can run them with `docker compose up` (see [docs/self-hosting.md](docs/self-hosting.md)). Bank connections and the other features below are plans, not things you can use yet. Please don't point it at real bank credentials for now.

<!-- Screenshots: none yet. Placeholder until the first usable release (0.1.0). -->
*Screenshots: not available yet.*

## What we're building

- One instance per household: several users, private accounts, and joint accounts with explicit rights.
- Aggregates accounts from your banks, with the connection method chosen by you for each bank.
- Budgets and rule-based categorisation, net worth history, positions, TWR and IRR.
- Self-hosted first: `docker compose up`, plus a desktop app. Your data stays yours.
- Read-only by design: Solde never initiates transfers or payments.
- A calm, legible interface in English, French, Italian, German and Spanish, with light and dark themes (see [DESIGN.md](DESIGN.md)).
- Bank credentials will be encrypted and kept away from the API and MCP layers by design (see [docs/security-model.md](docs/security-model.md)).

## Planned features (not built yet)

- Household with multiple users; private and joint accounts; no leakage between members.
- Direct bank connectors with daily sync and 2FA/SCA relayed in the UI.
- Enable Banking as a user-selectable alternative source.
- Budget history, rollover and spending breakdowns.
- Net worth history, unrealised gains, TWR/IRR, dividends, asset allocation, daily quotes, manual assets.
- MCP server with scoped tokens (read-only presets, audit log).
- Desktop app (Tauri): remote client mode, or local mode with SQLite and the same connectors.
- PostgreSQL or SQLite backend.
- Web and desktop UI in five languages (English, French, Italian, German, Spanish), amounts and dates in your locale.

## Bank support matrix

| Bank | Direct connector | Enable Banking | File import | V1 route | Status |
|------|------------------|----------------|-------------|----------|--------|
| Trade Republic (incl. positions and quotes) | Direct connector built and tested offline ([protocol](docs/connectors/trade-republic/protocol.md), [acceptance](docs/connectors/trade-republic/acceptance.md)); a sign-in again about every 24 hours ([study](docs/spikes/S1-trade-republic.md)) | Alternative; coverage to confirm, no labels and likely no positions | Statements (planned) | **Direct** | Go |
| Banque Populaire (BPCE) | Built, experimental, tested offline only ([protocol](docs/connectors/banque-populaire/protocol.md)): accounts and transactions for syncs you start, once its keypad table is recorded; the trusted-device sign-in for scheduled syncs ([ADR-0005](docs/adr/0005-unattended-trusted-device-relogin.md)) is built but switched off ([study](docs/spikes/S2-banque-populaire.md)) | Covered | OFX/CSV (planned) | **Direct**, Enable Banking if a condition fails | Conditional go: three facts still to prove |
| La Banque Postale | Direct connector built and tested offline ([protocol](docs/connectors/banque-postale/protocol.md), [acceptance](docs/connectors/banque-postale/acceptance.md)); live validation pending | Alternative; coverage to confirm | OFX/CSV (planned) | **Direct** | Open: live validation pending |

The go/no-go matrix and its open decisions are in [docs/spikes/M1-synthesis.md](docs/spikes/M1-synthesis.md); waivers live in [docs/release/waivers.md](docs/release/waivers.md). The Trade Republic, Banque Populaire and La Banque Postale direct connectors are built and tested offline; none has been validated on a real account yet. The table says which route each bank is planned to take in V1.

You choose, per bank, whether to use the direct connector or Enable Banking. There is **no automatic failover**: if a direct connector breaks, you are notified and offered to switch, and nothing is created or changed without your action. Direct connectors rely on private, undocumented bank APIs and may break at any time.

## Architecture overview

Modular Rust monolith (`solde-server`) serving a REST API (`/api/v1`) and MCP from one binary, a React SPA reused by the Tauri desktop app. The UI follows the Ledger design system in [DESIGN.md](DESIGN.md). Decisions are recorded in [docs/adr/0001-architecture-v1.md](docs/adr/0001-architecture-v1.md).

Crate dependency rules (simplified: a few extra edges to `core-domain` and `connector-sdk` are allowed). They are enforced in CI by `cargo xtask check-deps`:

```
core-domain <- storage, categorization, analytics, pricing <- services
services <- sync-facade <- api, mcp
sync -> sync-facade, services, secrets, registry, pricing
registry -> connectors/* -> connector-sdk
apps/server, apps/desktop -> api, mcp, services, sync (wiring)
FORBIDDEN: api|mcp|services|pricing|analytics -> secrets ; api|mcp -> sync ;
           connectors -> core-domain|storage
```

Bank connector crates may declare only `connector-sdk` and the crates listed in `crates/connectors/allowed-deps.toml` as direct dependencies, and reach the network only through the SDK clients. Want to add a bank? See [docs/connectors/writing-a-connector.md](docs/connectors/writing-a-connector.md).

## Installation

- **Server**: `docker compose up` (PostgreSQL) or `docker compose -f compose.sqlite.yaml up` (SQLite) from a checkout of this repository. Compose uses the server image `ghcr.io/jivadio/solde`, which each release from 0.1.0 on publishes for linux/amd64. Pin a version (`SOLDE_VERSION=0.1.0` in `.env`), which is the recommended setup. Once the image is published, Compose pulls it rather than building your checkout. Until the first release, it builds the image from source. To build from source on purpose (on ARM machines, for example), run `docker compose build server` or use `pull_policy: build` ([how](docs/self-hosting.md#choosing-a-version)). Then open <http://localhost:8080> and enter the one-time setup code the server prints in its log (`docker compose logs server | grep "setup code"`). A one-shot init container generates the master key into its own volume, apart from the data; you can also provide your own. The guide, with backups, home-network and reverse-proxy setups and upgrades, is [docs/self-hosting.md](docs/self-hosting.md).
- **Desktop** (planned): installers for macOS, Windows and Linux.

It is not ready for everyday use yet. The web app covers the first steps: setting up your household, signing in, an overview of where your accounts stand, inviting members (and revoking an invitation), manual accounts (with their current balance, which you can rename or correct) and transactions, sharing and API tokens. A Transactions page lists every visible transaction with category filters and lets you recategorize it in place. It also has flat categories with categorization rules and recurring monthly budgets per category. Its Banks page connects a bank, answers its 2FA checks and offers Enable Banking when a direct connector breaks. Enable Banking is wired but experimental (validated offline only, no live run yet). The Trade Republic direct connector is built and tested offline (`Experimental`): it syncs accounts, transactions, positions and quotes, but has not been validated on a real account yet. The Banque Populaire direct connector is built but tested offline only (it needs its keypad table before it can sign in). The La Banque Postale direct connector is also built and tested offline (`Experimental`): it syncs checking and regulated savings accounts and their statements, not yet validated on a real account; its login runs in the browser helper, where you tap the code on the bank's own keypad. The interface is in English until the translations land.

## Configuration

The server reads its settings from environment variables (the compose files set sensible values for you):

| Variable | Default | What it does |
|----------|---------|--------------|
| `SOLDE_DATABASE_URL` | *(required)* | `postgres://user:password@host:5432/solde` or `sqlite:///path/to/solde.db`. For PostgreSQL on another machine add `?sslmode=verify-full` (and `sslrootcert=` for your own CA), see [docs/self-hosting.md](docs/self-hosting.md#postgresql-on-another-machine). Migrations run at startup; the server refuses a database created by a newer Solde. |
| `SOLDE_MASTER_KEY_FILE` | *(required)* | File holding the master key: 32 random bytes in base64 (`head -c 32 /dev/urandom \| base64 > master.key`). Without it the server refuses to start. With Docker Compose, the `keygen` service creates it. |
| `SOLDE_LISTEN_ADDR` | `0.0.0.0:8080` | Address and port to listen on. `solde-server healthcheck` (the image's Docker `HEALTHCHECK`) probes `/healthz` on this port. |
| `SOLDE_WEB_DIR` | *(unset)* | Directory of the built web app (`apps/web/dist`), read into memory at startup. The Docker image sets it. Unset, `/` shows a short placeholder page. |
| `SOLDE_INSECURE_COOKIES` | `0` | `1` drops the `Secure` flag (and the `__Host-` prefix) from the session cookie, for a plain-HTTP home network. The server warns at startup and the web app shows a warning on every screen; never use it on the internet. Most browsers accept secure cookies on `http://localhost` anyway. |
| `SOLDE_TRUSTED_PROXIES` | *(empty)* | Comma-separated IPs or CIDR ranges of your reverse proxies. Only requests coming from them may set the client address through `X-Forwarded-For` (used by the login, setup and invitation rate limit). |
| `SOLDE_PUBLIC_URL` | *(unset)* | Public URL of this instance (e.g. `https://solde.example.com`), needed for bank consent redirects: the bank sends the browser back to `{SOLDE_PUBLIC_URL}/api/v1/connectors/{connector}/callback`. Must be `https://` unless `SOLDE_INSECURE_COOKIES=1`. Unset, redirect-based bank consent is unavailable. |
| `SOLDE_BROWSER_HELPER_TOKEN` | *(unset)* | Bearer token of the local browser helper (32 characters or more), shared with the helper's own environment. Unset, bank logins that need a real browser fail cleanly (the La Banque Postale login). See [services/browser-helper/README.md](services/browser-helper/README.md). |
| `SOLDE_BROWSER_HELPER_PORT` | `8765` | Port of the browser helper on `127.0.0.1`. |
| `RUST_LOG`, `SOLDE_LOG_FORMAT` | `info`, text | Log level, and `json` for JSON logs. |

Back up the master key separately from the database: `solde-server admin export-key` (with Compose, `docker compose run --rm server admin export-key`) prints it, and that is the only time it is ever printed. Without it, saved bank credentials cannot be decrypted (your financial data stays readable). See [docs/security-model.md](docs/security-model.md) for how sign-in, cookies and the rate limit work.

## Roadmap

| Milestone | Scope |
|-----------|-------|
| 0 | Repository, governance, CI (done) |
| 1 | Feasibility studies, go/no-go per bank: reports in, decisions open ([synthesis](docs/spikes/M1-synthesis.md)) |
| 2 | Core, household, auth, deployment (0.1.0): built, release pending |
| 3 | Connector SDK, sync, 2FA, Enable Banking |
| 4 | Budgets and categorisation |
| 5 | Direct connectors (BP, LBP, Trade Republic) |
| 6 | Net worth, quotes, analytics |
| 7 | MCP server |
| 8 | Desktop (Tauri) |
| 9 | Hardening, 1.0 |

If a bank turns out not to be feasible, we plan a fallback: importing OFX/CSV files and Trade Republic statements.

## Heads-up on bank access

Direct connectors use private, undocumented bank APIs. We are not affiliated with any bank, automated access may go against a bank's terms, and connectors can break at any time. You run it on your own machine, at your own risk, with no warranty.

## License

[GNU AGPL-3.0](LICENSE), SPDX identifier `AGPL-3.0-or-later`.

## Come and help!

Whether you write Rust or TypeScript, own a bank account we should support, can improve the docs, or just have an idea: you're very welcome. Start with [CONTRIBUTING.md](CONTRIBUTING.md) (and [DESIGN.md](DESIGN.md) for anything visual); a small issue or PR is a great start. Found a security problem? See [SECURITY.md](SECURITY.md).
