// SPDX-License-Identifier: AGPL-3.0-or-later
//! The background scheduler: one polling loop per server process.
//!
//! Every [`SCHEDULER_INTERVAL`] it turns due schedules into jobs and starts at
//! most [`MAX_CONCURRENT_JOBS`] due jobs, each in its own task. A job waiting
//! on a 2FA challenge therefore never delays the other connections' syncs.
//!
//! On shutdown it stops claiming new jobs and aborts the running ones: their
//! leases expire on their own and the next start reclaims them, and the
//! challenges they parked disappear with them (see the broker).

use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use tokio::sync::watch;
use tokio::task::{JoinHandle, JoinSet};

use crate::engine::SyncEngine;

/// How often the scheduler looks for due work.
pub const SCHEDULER_INTERVAL: Duration = Duration::from_secs(5);

/// How many jobs the scheduler runs at once. Correctness never depends on it
/// (the store keeps one active job per connection); it only stops one slow
/// connection from delaying the others.
pub const MAX_CONCURRENT_JOBS: usize = 4;

/// Starts the loop. Send `true` on `shutdown` to stop it.
pub fn spawn_scheduler(
    engine: Arc<SyncEngine>,
    interval: Duration,
    mut shutdown: watch::Receiver<bool>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut running: JoinSet<()> = JoinSet::new();
        loop {
            tokio::select! {
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() {
                        break;
                    }
                }
                () = tokio::time::sleep(interval) => {
                    // Reap finished ticks before deciding to start another.
                    while running.try_join_next().is_some() {}
                    if running.len() >= MAX_CONCURRENT_JOBS {
                        continue;
                    }
                    let engine = Arc::clone(&engine);
                    running.spawn(async move {
                        if let Err(err) = engine.poll_once(Utc::now()).await {
                            // `SyncError`'s text is generic by construction.
                            tracing::warn!(error = %err, "sync tick failed");
                        }
                    });
                }
            }
        }
        // Stop claiming new work; a job cut short leaves its lease to expire.
        running.abort_all();
        while running.join_next().await.is_some() {}
        tracing::info!("sync scheduler stopped");
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use solde_connector_sdk::{ConnectorError, ConnectorManifest};
    use solde_services::Store;
    use solde_sync_facade::{Requester, SyncTrigger};

    use crate::engine::{BuiltConnector, ConnectorSource, SyncConfig};

    /// A connector source with nothing registered: `poll_once` finds no
    /// claimable job and returns at once.
    struct NoConnectors;

    impl ConnectorSource for NoConnectors {
        fn build(
            &self,
            _connector_id: &str,
            _signer: Option<std::sync::Arc<dyn solde_connector_sdk::RequestSigner>>,
        ) -> Result<BuiltConnector, ConnectorError> {
            Err(ConnectorError::Unsupported)
        }

        fn manifest(&self, _connector_id: &str) -> Option<ConnectorManifest> {
            None
        }
    }

    /// An obviously fake master key: bytes 0..32 in base64.
    fn fake_key() -> String {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.encode((0u8..32).collect::<Vec<u8>>())
    }

    async fn engine() -> Arc<SyncEngine> {
        let store: Arc<dyn Store> = solde_services::connect("sqlite::memory:")
            .await
            .expect("in-memory store");
        let key = crate::MasterKey::from_base64(&fake_key()).expect("valid key");
        Arc::new(SyncEngine::new(
            store,
            &key,
            1,
            Arc::new(NoConnectors),
            SyncConfig::with_worker("scheduler-test"),
        ))
    }

    #[tokio::test]
    async fn the_real_loop_stops_when_asked() {
        let (sender, receiver) = watch::channel(false);
        let handle = spawn_scheduler(engine().await, Duration::from_millis(10), receiver);
        // Let a few ticks run, then ask it to stop.
        tokio::time::sleep(Duration::from_millis(50)).await;
        sender.send(true).expect("send");
        tokio::time::timeout(Duration::from_secs(2), handle)
            .await
            .expect("the loop must stop")
            .expect("the task must not panic");
    }

    /// A tick that never finishes must not keep the loop from stopping.
    #[tokio::test]
    async fn a_slow_job_does_not_delay_shutdown() {
        let (sender, receiver) = watch::channel(false);
        // The engine here never blocks (no connection exists), so this pins
        // the shutdown path itself: the loop returns without waiting for its
        // tasks. The job-level version lives in the acceptance suite.
        let handle = spawn_scheduler(engine().await, Duration::from_millis(10), receiver);
        tokio::time::sleep(Duration::from_millis(30)).await;
        sender.send(true).expect("send");
        tokio::time::timeout(Duration::from_secs(2), handle)
            .await
            .expect("shutdown must not wait for running jobs")
            .expect("no panic");
    }

    /// The public entry point is usable, and an unknown requester has nothing
    /// to read: a smoke test that the harness ties together.
    #[tokio::test]
    async fn an_empty_store_has_nothing_to_claim() {
        let engine = engine().await;
        let requester = Requester {
            user: solde_core_domain::UserId::from_u128(1),
            household: solde_core_domain::HouseholdId::from_u128(2),
        };
        let job = engine
            .get_job(requester, "not-a-job")
            .await
            .expect_err("unknown job");
        assert_eq!(job.to_string(), "not found");
    }
}
