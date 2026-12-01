// SPDX-License-Identifier: AGPL-3.0-or-later
//! Synchronization engine: orchestrator, jobs, scheduler, deduplication,
//! source switching and quotes.
//!
//! Built so far:
//!
//! - [`source`]: the source choice of a bank (direct connector or Enable
//!   Banking). A broken direct connector gives one notification and a
//!   proposal; the source changes only on an explicit user request.
//! - [`dedup`]: the deterministic matching that runs at such a switch, so the
//!   new source's first fetch adds no duplicate of what the old one stored.
//! - The master key type for the application binaries: only this crate may
//!   depend on `solde-secrets`, so binaries load the key through here. The key
//!   will move into the sync engine's vault in M3.
//!
//! Jobs, the scheduler and the day-to-day ingestion are still to come.

pub mod dedup;
pub mod source;

pub use solde_secrets::{KeyError, MASTER_KEY_LEN, MasterKey};
