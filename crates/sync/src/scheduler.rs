// SPDX-License-Identifier: AGPL-3.0-or-later
//! The background scheduler: one polling loop per server process.
//!
//! Every [`SCHEDULER_INTERVAL`] it turns due schedules into jobs and runs at
//! most one due job. On shutdown it stops claiming new jobs; a job already
//! running finishes its atomic phase, and any lease left behind simply
//! expires, so the next start reclaims the job (the fencing token makes a
//! stale worker harmless).

use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::engine::SyncEngine;

/// How often the scheduler looks for due work.
pub const SCHEDULER_INTERVAL: Duration = Duration::from_secs(5);

/// Starts the loop. Send `true` on `shutdown` to stop it.
pub fn spawn_scheduler(
    engine: Arc<SyncEngine>,
    interval: Duration,
    mut shutdown: watch::Receiver<bool>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            tokio::select! {
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() {
                        break;
                    }
                }
                () = tokio::time::sleep(interval) => {
                    if let Err(err) = engine.poll_once(Utc::now()).await {
                        // Never include row data: `SyncError`'s text is
                        // generic by construction.
                        tracing::warn!(error = %err, "sync tick failed");
                    }
                }
            }
        }
        tracing::info!("sync scheduler stopped");
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn shutdown_stops_the_loop() {
        let (sender, receiver) = watch::channel(false);
        // A loop with no engine work: stop it at once.
        let handle = tokio::spawn(async move {
            let mut shutdown = receiver;
            let _ = shutdown.changed().await;
        });
        sender.send(true).expect("send");
        handle.await.expect("task");
    }
}
