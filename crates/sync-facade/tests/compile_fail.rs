// SPDX-License-Identifier: AGPL-3.0-or-later
//! The interactive sync entry point is a separate trait, so whoever only
//! holds a `SyncTrigger` (the MCP server) cannot call it, even when Cargo
//! unifies the `intake` feature into its build.
#![cfg(all(feature = "trigger", feature = "intake"))]

#[test]
fn trigger_holder_cannot_request_interactive_sync() {
    let t = trybuild::TestCases::new();
    t.pass("tests/ui/interactive_sync_for_api.rs");
    t.compile_fail("tests/ui/mcp_cannot_request_interactive_sync.rs");
}
