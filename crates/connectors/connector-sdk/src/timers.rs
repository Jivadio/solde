// SPDX-License-Identifier: AGPL-3.0-or-later
//! Sleeps, for connectors that must poll a bank.
//!
//! A bank connector has no async runtime of its own; polling a confirmation
//! endpoint needs a delay, so the SDK provides it.
//!
//! [`pause`] is unbounded by itself: a polling loop must cap its attempts, and
//! a loop that runs beside [`LoginContext::challenge_or_confirm`] is already
//! bounded by the challenge's timeout.

use std::time::Duration;

/// Sleeps for `duration` on the SDK's async runtime.
pub async fn pause(duration: Duration) {
    tokio::time::sleep(duration).await;
}
