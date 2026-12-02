# Connector template

A `cargo generate` template for a new bank connector. It gives you the crate
skeleton, the `manifest()` and the `BankConnector` implementation with the 2FA
rule already in place; you fill in your bank's protocol.

For a complete, working example with a documented fake API, fixtures and the
full test suite to copy, read `crates/connectors/fake-bank` and
[`docs/connectors/writing-a-connector.md`](../../docs/connectors/writing-a-connector.md).

## Generate a connector

Pick a short lowercase id for your bank, the same one you want in the registry
(`bank-<id>`) and in the crate name suffix (`solde-connector-<id>`):

```sh
cargo generate --path templates/connector --name my-bank --destination crates/connectors
```

This writes `crates/connectors/my-bank/` with the package
`solde-connector-my-bank`, the connector id `my-bank` and the protocol document
path `docs/connectors/my-bank/protocol.md`. Do not pass the `solde-connector-`
prefix to `--name`: it is added for you.

## This directory is not a crate of the workspace

`templates/` is excluded in the root `Cargo.toml`, so `cargo build --workspace`,
`cargo fmt`, clippy, the tests and the connector guardrails never see it. The
files here carry `{{project-name}}` and `*.workspace = true`, which only make
sense once rendered inside the workspace: **the template itself does not
compile in place**, and that is expected.

## Steps after generating

The workspace files are owned by maintainers (`crates/connectors/allowed-deps.toml`,
the root `Cargo.toml`, `xtask/`). Ask for them, or open a small separate PR:

1. Add `crates/connectors/my-bank` to `members` in the root `Cargo.toml`.
2. Add `("solde-connector-my-bank", &["solde-connector-sdk"])` to
   `ALLOWED_EDGES` in `xtask/src/check_deps.rs`.
3. Register the connector in `crates/connectors/registry` behind a `bank-my-bank`
   feature once it works (not before: the registry refuses `Planned` entries).
4. Then check it: `cargo check -p solde-connector-my-bank`,
   `cargo xtask check-deps`, `cargo xtask clippy-connectors`.

Compilation and the connector guardrails only run once the crate is a workspace
member: there is no dedicated template CI job yet, so the rendering is reviewed
by hand. Keep the template small; `fake-bank` stays the single source of truth
for tests and fixtures.
