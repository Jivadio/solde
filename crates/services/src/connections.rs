// SPDX-License-Identifier: AGPL-3.0-or-later
//! Bank connections as their owner sees them: listing, reading, deleting,
//! the sync schedule and the switch-proposal dismissal.
//!
//! A connection belongs to exactly one member, the one who entered its
//! credentials: only they may see it, sync it or answer its 2FA. Any other
//! member, the admin included, gets [`ServiceError::NotFound`], exactly like
//! an unknown id, so nothing about another member's bank leaks.
//!
//! Creating a connection and changing its source need the sync engine (it
//! seals credentials and owns the source-choice rules), so they live behind
//! `solde-sync-facade`; everything here only reads and writes the store.

use chrono::Utc;
use solde_core_domain::{BankApplicationId, Connection, ConnectionId, SyncJobId};
use solde_storage::{BankApplication, ConnectionSourceState, Store, SyncJob, SyncSchedule};

use crate::{ServiceError, Timestamp, ValidationError, Viewer};

/// Shortest schedule interval: one sync an hour.
pub const MIN_SYNC_INTERVAL_SECONDS: u32 = 60 * 60;

/// Longest schedule interval: one sync a week.
pub const MAX_SYNC_INTERVAL_SECONDS: u32 = 7 * 24 * 60 * 60;

/// The interval a new connection's schedule starts with: every six hours, so
/// at most four syncs a day.
pub const DEFAULT_SYNC_INTERVAL_SECONDS: u32 = 6 * 60 * 60;

/// Everything stored about one connection, minus its secrets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectionSummary {
    pub connection: Connection,
    /// The automatic sync schedule, if one was set.
    pub schedule: Option<SyncSchedule>,
    /// The job occupying the connection (queued, running or waiting for the
    /// owner), if any.
    pub active_job: Option<SyncJob>,
    /// The most recent job, whatever its status.
    pub latest_job: Option<SyncJob>,
    /// The source choice and the direct connector's health.
    pub source: ConnectionSourceState,
    /// When the bank announced its consent or session will stop working, if
    /// it announced it. The UI derives its renewal notices from this; a past
    /// instant on a healthy session means "unknown", not "expired".
    pub consent_valid_until: Option<Timestamp>,
    /// The bank application this connection reuses, if any.
    pub application: Option<BankApplicationId>,
}

/// The connection, if the viewer owns it in their household.
/// [`ServiceError::NotFound`] otherwise, the same as an unknown id.
pub async fn owned_connection(
    store: &dyn Store,
    viewer: &Viewer,
    id: ConnectionId,
) -> Result<Connection, ServiceError> {
    store
        .get_connection(id)
        .await?
        .filter(|connection| {
            connection.household_id == viewer.household_id()
                && connection.owner_user_id == viewer.user_id()
        })
        .ok_or(ServiceError::NotFound)
}

/// The viewer's own connections, oldest first. Other members' connections
/// are never listed.
pub async fn list_connections(
    store: &dyn Store,
    viewer: &Viewer,
) -> Result<Vec<ConnectionSummary>, ServiceError> {
    let connections = store.list_connections(viewer.household_id()).await?;
    let mut owned = Vec::new();
    for connection in connections {
        if connection.owner_user_id == viewer.user_id() {
            owned.push(summary(store, connection).await?);
        }
    }
    Ok(owned)
}

/// One of the viewer's connections.
pub async fn get_connection(
    store: &dyn Store,
    viewer: &Viewer,
    id: ConnectionId,
) -> Result<ConnectionSummary, ServiceError> {
    let connection = owned_connection(store, viewer, id).await?;
    summary(store, connection).await
}

/// One sync job of one of the viewer's connections. A job of another
/// member's connection answers [`ServiceError::NotFound`], like an unknown id.
pub async fn get_sync_job(
    store: &dyn Store,
    viewer: &Viewer,
    id: SyncJobId,
) -> Result<SyncJob, ServiceError> {
    let job = store
        .get_sync_job(id)
        .await?
        .filter(|job| job.household_id == viewer.household_id())
        .ok_or(ServiceError::NotFound)?;
    owned_connection(store, viewer, job.connection_id).await?;
    Ok(job)
}

/// Deletes one of the viewer's connections, with its sources, jobs and
/// schedule. The accounts it created and their transactions stay. The
/// ownership check is repeated by the store in the delete itself.
pub async fn delete_connection(
    store: &dyn Store,
    viewer: &Viewer,
    id: ConnectionId,
) -> Result<(), ServiceError> {
    owned_connection(store, viewer, id).await?;
    if store.delete_connection(viewer.user_id(), id).await? {
        Ok(())
    } else {
        Err(ServiceError::NotFound)
    }
}

/// Sets the automatic sync schedule of one of the viewer's connections:
/// every `interval_seconds` (between [`MIN_SYNC_INTERVAL_SECONDS`] and
/// [`MAX_SYNC_INTERVAL_SECONDS`]), or never when `enabled` is false. The next
/// run is one interval from now.
///
/// Scheduled syncs always run unattended: they never start a 2FA challenge.
pub async fn set_connection_schedule(
    store: &dyn Store,
    viewer: &Viewer,
    id: ConnectionId,
    interval_seconds: u32,
    enabled: bool,
) -> Result<SyncSchedule, ServiceError> {
    if !(MIN_SYNC_INTERVAL_SECONDS..=MAX_SYNC_INTERVAL_SECONDS).contains(&interval_seconds) {
        return Err(ValidationError::InvalidInterval.into());
    }
    let connection = owned_connection(store, viewer, id).await?;
    let schedule = SyncSchedule {
        connection_id: connection.id,
        interval_seconds,
        next_run_at: next_run(Utc::now(), interval_seconds),
        enabled,
    };
    Ok(store.set_sync_schedule(schedule).await?)
}

/// The schedule a new connection starts with: every
/// [`DEFAULT_SYNC_INTERVAL_SECONDS`], first run one interval after `now`.
pub fn default_schedule(connection: ConnectionId, now: Timestamp) -> SyncSchedule {
    SyncSchedule {
        connection_id: connection,
        interval_seconds: DEFAULT_SYNC_INTERVAL_SECONDS,
        next_run_at: next_run(now, DEFAULT_SYNC_INTERVAL_SECONDS),
        enabled: true,
    }
}

/// Hides the "switch to Enable Banking" proposal of the current breakage of
/// one of the viewer's connections. A later breakage shows a new one.
/// [`ServiceError::Conflict`] when no proposal stands (the direct connector
/// works, or Enable Banking is already the source).
pub async fn dismiss_source_proposal(
    store: &dyn Store,
    viewer: &Viewer,
    id: ConnectionId,
) -> Result<(), ServiceError> {
    owned_connection(store, viewer, id).await?;
    let state = store
        .connection_source_state(id)
        .await?
        .ok_or(ServiceError::NotFound)?;
    if state.source != solde_core_domain::SyncSourceKind::Direct {
        return Err(ServiceError::Conflict);
    }
    if store.dismiss_source_proposal(id).await? {
        Ok(())
    } else {
        Err(ServiceError::Conflict)
    }
}

fn next_run(now: Timestamp, interval_seconds: u32) -> Timestamp {
    now + chrono::Duration::seconds(i64::from(interval_seconds))
}

async fn summary(
    store: &dyn Store,
    connection: Connection,
) -> Result<ConnectionSummary, ServiceError> {
    let id = connection.id;
    Ok(ConnectionSummary {
        schedule: store.get_sync_schedule(id).await?,
        active_job: store.active_sync_job(id).await?,
        latest_job: store.latest_sync_job(id).await?,
        source: store
            .connection_source_state(id)
            .await?
            .ok_or(ServiceError::NotFound)?,
        consent_valid_until: store.connection_consent_expiry(id).await?,
        application: store.connection_application(id).await?,
        connection,
    })
}

/// The application, if the viewer owns it in their household.
/// [`ServiceError::NotFound`] otherwise, the same as an unknown id.
pub async fn owned_bank_application(
    store: &dyn Store,
    viewer: &Viewer,
    id: BankApplicationId,
) -> Result<BankApplication, ServiceError> {
    store
        .get_bank_application(id)
        .await?
        .filter(|application| {
            application.household_id == viewer.household_id()
                && application.owner_user_id == viewer.user_id()
        })
        .ok_or(ServiceError::NotFound)
}

/// The viewer's own applications, oldest first. Other members' applications
/// are never listed.
pub async fn list_bank_applications(
    store: &dyn Store,
    viewer: &Viewer,
) -> Result<Vec<BankApplication>, ServiceError> {
    Ok(store
        .list_bank_applications(viewer.household_id(), viewer.user_id())
        .await?)
}

/// One of the viewer's applications, without its secret.
pub async fn get_bank_application(
    store: &dyn Store,
    viewer: &Viewer,
    id: BankApplicationId,
) -> Result<BankApplication, ServiceError> {
    owned_bank_application(store, viewer, id).await
}

/// Deletes one of the viewer's applications. An application still used by a
/// connection cannot be deleted: the owner must detach or delete those
/// connections first, so nothing drops silently.
pub async fn delete_bank_application(
    store: &dyn Store,
    viewer: &Viewer,
    id: BankApplicationId,
) -> Result<(), ServiceError> {
    owned_bank_application(store, viewer, id).await?;
    if !store.connections_for_application(id).await?.is_empty() {
        return Err(ServiceError::Conflict);
    }
    if store.delete_bank_application(viewer.user_id(), id).await? {
        Ok(())
    } else {
        Err(ServiceError::NotFound)
    }
}
