// SPDX-License-Identifier: AGPL-3.0-or-later
// What `solde-api` holds: an `InteractiveSync` implementation may request an
// interactive sync (the owner path).
use solde_core_domain::ConnectionId;
use solde_sync_facade::{InteractiveSync, Requester};

async fn api_handler<T: InteractiveSync>(sync: &T, requester: Requester, connection: ConnectionId) {
    let _ = sync.request_interactive_sync(requester, connection).await;
}

fn main() {}
