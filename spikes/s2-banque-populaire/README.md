# S2 spike: Banque Populaire

Throwaway tool for spike S2 (issue #35). It is not shipped and not a connector.
Read `docs/spikes/S2-banque-populaire.md` first: it explains the protocol, the
safety rules and how to run a real session (`--region`, `--probe-minutes`).

- `src/`: the Rust binary (login driver client, replay chain, scrubbed report).
- `driver/login.mjs`: the Playwright login driver (JSON lines over a pipe).
- `web/`: remote-browser page to do the login from a browser (see `web/README.md`).
- `tests/fake_bank.rs`: end-to-end tests against a fake bank on loopback.

Test: `cargo test -p solde-spike-s2-banque-populaire` (no real network).
