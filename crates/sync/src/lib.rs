// SPDX-License-Identifier: AGPL-3.0-or-later
//! Synchronization engine: jobs, scheduler, leases, retries, idempotent
//! ingestion, deduplication at a source switch and quotes.
//!
//! Built so far:
//!
//! - [`source`]: the source choice of a bank (direct connector or Enable
//!   Banking). A broken direct connector gives one notification and a
//!   proposal; the source changes only on an explicit user request.
//! - [`dedup`]: the deterministic matching that runs at such a switch, so the
//!   new source's first fetch adds no duplicate of what the old one stored.
//! - [`SyncEngine`]: claims one job per connection under a lease renewed while
//!   a 2FA challenge waits, classifies retries, ingests transactions
//!   idempotently, and is the only place bank credentials are opened (see
//!   `docs/sync/engine.md`).
//!
//! It is the only crate that may depend on `solde-secrets`, so it owns the
//! vault and re-exports the master key type for the application binaries.
//!
//! ```no_run
//! # async fn example(store: std::sync::Arc<dyn solde_services::Store>, key: solde_sync::MasterKey)
//! # -> Result<(), Box<dyn std::error::Error>> {
//! let engine = solde_sync::SyncEngine::new(
//!     store,
//!     &key,
//!     1,
//!     std::sync::Arc::new(solde_sync::RegistryConnectors::new()),
//!     solde_sync::SyncConfig::default(),
//! );
//! engine.poll_once(chrono::Utc::now()).await?;
//! # Ok(())
//! # }
//! ```

mod broker;
mod credentials;
mod engine;
mod events;
mod mapping;
mod scheduler;

pub mod dedup;
pub mod source;

pub use broker::{ChallengeRegistry, ConnectionChallenges};
pub use engine::{
    BuiltConnector, ConnectorSource, RegistryConnectors, SyncConfig, SyncEngine, SyncError,
};
pub use events::{EVENT_BUFFER, EventBus, Subscription};
pub use scheduler::{SCHEDULER_INTERVAL, spawn_scheduler};

pub use solde_secrets::{KeyError, MASTER_KEY_LEN, MasterKey};
pub use solde_sync_facade::ConsentCallback;
