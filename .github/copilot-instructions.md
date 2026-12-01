# Copilot instructions

Full guidance lives in [AGENTS.md](../AGENTS.md). Most important rules:

- Never write real credentials, tokens, IBANs, names or transactions anywhere. Use obviously fake data.
- Only `crates/sync` may depend on `crates/secrets`; `api` and `mcp` go through `sync-facade`. Bank connectors declare as direct dependencies only `connector-sdk` and the crates in `crates/connectors/allowed-deps.toml`, and do all network access through the SDK `HttpClient`/`WsClient`/`BrowserClient` and never use `std::process`, `std::env` or the system time (guide: `docs/connectors/writing-a-connector.md`). Check with `cargo xtask check-deps`, `cargo xtask fixtures-scrub-check` and `cargo xtask clippy-connectors`.
- REST API changes: refresh the committed OpenAPI with `cargo xtask openapi`, then the web client types with `pnpm --dir apps/web api:generate` (CI checks both). Responses and logs never contain passwords, hashes or tokens (except the one response creating a token); errors use stable `code`s and no personal data.
- Database changes: one SQL migration per backend in `crates/storage/migrations/{postgres,sqlite}/` with the same name and schema (`cargo xtask schema-parity`), and a contract test in `crates/storage/tests/contract.rs` for every new `Store` method.
- `unsafe` is forbidden, `unwrap()` is denied outside tests, and panic payloads must never be logged.
- Secret-holding types have no `Debug`/`Serialize`/`Clone`. Unattended syncs never trigger 2FA. Bank-provided text is untrusted.
- UI follows `DESIGN.md`: CSS token variables only (breakpoints `md` 768px and `lg` 1024px are the only literal lengths), secondary forms in dialogs (native `<dialog>`, Esc closes, focus returns), destructive actions in a row menu with a confirmation, no hard-coded copy (keys in `apps/web/src/i18n/locales/en.json`, same keys in every EFIGS catalogue), locale-aware amount and date formatting, money as integer minor units parsed without floats, with the decimals from the API's `minor_digits` (ISO 4217), never from `Intl`.
- The server sends the web app with a strict CSP (`script-src 'self'`, `style-src 'self'`, no `'unsafe-inline'`): no inline `<script>`, `<style>` or `style="..."` in `apps/web/index.html`, no third-party origins. Unknown `/api` paths must stay JSON 404s. Changing the `Dockerfile`, compose files or startup: run `scripts/e2e-compose.sh` on both compose files.
- Conventional Commits, signed off (`git commit -s`). Add tests with behaviour changes.
- When a change affects what the docs describe (features, architecture, rules, commands, names), update the affected docs in the same PR: `README.md`, `AGENTS.md`, `CONTRIBUTING.md`, `DESIGN.md`, `docs/` and `.github/copilot-instructions.md`.
- Before finishing: `cargo fmt --all --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`, `cargo nextest run --workspace --locked`.
