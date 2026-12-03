# Documentation

We are at the very start. Pages marked "planned" describe where we are heading, not what exists today.

- [self-hosting.md](self-hosting.md) - run your own instance with Docker Compose: quickstart, health check, choosing a version, remote PostgreSQL over TLS, backing up the key and the data, home network, reverse proxy, upgrades
- [reverse-proxy.md](reverse-proxy.md) - put Solde behind nginx, Caddy or Traefik: HTTPS, trusted proxies, what the proxy must not do
- [architecture.md](architecture.md) - architecture overview (coming soon)
- [sync/engine.md](sync/engine.md) - the sync engine: jobs, leases and fencing, the scheduler, 2FA rules, events, the source choice, retries, and idempotent transaction ingestion
- [api/connections.md](api/connections.md) - the bank connection API: connecting a bank, schedules, source choice, syncing, 2FA challenges, and the server-sent event stream
- [../DESIGN.md](../DESIGN.md) - the Ledger design system: tokens, components, voice and localization
- [adr/0001-architecture-v1.md](adr/0001-architecture-v1.md) - architecture decision record for V1
- [security-model.md](security-model.md) - sign-in, sessions, CSRF, rate limit, bank connections, master key and secrets (partly planned)
- [spikes/M1-synthesis.md](spikes/M1-synthesis.md) - M1 synthesis: the go/no-go matrix of the feasibility studies, per bank, and the decisions still open
- [release/waivers.md](release/waivers.md) - acceptance criteria a release does not meet, and the route users get instead
- [spikes/](spikes/) - feasibility studies; start with [spikes/enable-banking.md](spikes/enable-banking.md) (Enable Banking for a self-hoster: terms, coverage, consent, callback), [spikes/S5-sqlx-dual-backend.md](spikes/S5-sqlx-dual-backend.md) (one SQLx store for PostgreSQL and SQLite), [spikes/S1-trade-republic.md](spikes/S1-trade-republic.md) (Trade Republic: login, 2FA, positions, quotes; probe in `spikes/trade-republic/`), [spikes/S2-banque-populaire.md](spikes/S2-banque-populaire.md) (Banque Populaire: IAG login, Sécur'Pass, accounts, transactions, unattended limits; probe in `spikes/banque-populaire/`), [spikes/S6-rmcp.md](spikes/S6-rmcp.md) (MCP over Streamable HTTP and stdio; probe in `spikes/mcp-axum/`) and [spikes/S7-tauri.md](spikes/S7-tauri.md) (Tauri 2 desktop transport: URI scheme into the router, keyring, deep links; probe in `spikes/tauri/`)
- [connectors/writing-a-connector.md](connectors/writing-a-connector.md) - how to write a bank connector; per-bank notes live in [connectors/](connectors/)

## For maintainers

Automated PR reviews use CodeRabbit; its configuration is in [`.coderabbit.yaml`](../.coderabbit.yaml). Installing the CodeRabbit GitHub App on the repository is a maintainer action.

Releases are prepared by release-please, which runs with a token from a dedicated GitHub App (the default Actions token is not allowed to open pull requests here). The app needs read and write access to Contents, Pull requests and Issues on this repository only. Its Client ID goes in the `RELEASE_APP_CLIENT_ID` repository variable and its private key in the `RELEASE_APP_PRIVATE_KEY` secret. Until both are set, the release job is skipped.

When release-please tags a release (on the push that merges its release PR), the same workflow builds the `Dockerfile` and pushes the server image from the tagged commit to `ghcr.io/jivadio/solde:<version>` and `:latest` (re-running an older release's job never moves `latest` back), for linux/amd64 only for now (multi-arch builds, SBOM and signing will come later). That job alone gets `packages: write`, through the default Actions token; it uses no build cache. After the first publish, check the package settings on GitHub: the package should be linked to this repository and its visibility set to public, so self-hosters can pull it without signing in.
