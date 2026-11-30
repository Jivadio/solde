// SPDX-License-Identifier: AGPL-3.0-or-later
// What `solde-mcp` holds: something that implements `SyncTrigger`. Even with
// `intake` unified into the build and `InteractiveSync` in scope, a
// `SyncTrigger` bound gives no way to request an interactive sync.
use solde_core_domain::ConnectionId;
use solde_sync_facade::{InteractiveSync, Requester, SyncTrigger};

async fn mcp_tool<T: SyncTrigger>(trigger: &T, requester: Requester, connection: ConnectionId) {
    let _ = trigger.request_interactive_sync(requester, connection).await;
}

fn main() {}
