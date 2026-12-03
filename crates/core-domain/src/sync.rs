// SPDX-License-Identifier: AGPL-3.0-or-later
//! Sync job lifecycle: what a job is doing, and who asked for it.
//!
//! A job never holds credentials or 2FA answers; it only records how the sync
//! was started and where it stands. What the requester may do with it is
//! decided elsewhere (`services`), like every other visibility rule.

/// Where a sync job stands.
///
/// [`SyncJobStatus::Queued`], [`SyncJobStatus::Running`] and
/// [`SyncJobStatus::NeedsUserAction`] are active: at most one job per bank
/// connection may be in one of these states at a time. Succeeded and failed
/// jobs are terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SyncJobStatus {
    /// Accepted, not started or waiting for its next attempt.
    Queued,
    /// A worker holds the lease and is running it.
    Running,
    /// Waiting for the connection owner: an unattended sync needed strong
    /// authentication. The job stays active and no new job is started for the
    /// connection until the owner resumes it or it is abandoned.
    NeedsUserAction,
    /// Finished and committed everything it fetched.
    Succeeded,
    /// Finished without storing: a permanent connector error, or a retry
    /// budget that ran out.
    Failed,
}

impl SyncJobStatus {
    /// Whether the job occupies the connection (one active job at a time).
    pub fn is_active(self) -> bool {
        matches!(self, Self::Queued | Self::Running | Self::NeedsUserAction)
    }

    /// Whether the job is over for good.
    pub fn is_terminal(self) -> bool {
        !self.is_active()
    }
}

/// How a sync job was started. Only [`SyncTriggerKind::UserInteractive`] may
/// start a 2FA/SCA challenge, and only for the connection owner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SyncTriggerKind {
    /// The scheduler reached the connection's next run time.
    Scheduled,
    /// The MCP server asked for a sync: always unattended.
    Mcp,
    /// The connection owner clicked "sync now": may answer a challenge.
    UserInteractive,
}

impl SyncTriggerKind {
    /// Whether this trigger may start an interactive 2FA/SCA challenge.
    pub fn may_interact(self) -> bool {
        matches!(self, Self::UserInteractive)
    }
}

/// Where a bank connection's transactions come from: the bank's own
/// connector, or the Enable Banking aggregator (ADR-0001).
///
/// The user picks it; a sync never changes it. Only the active source of a
/// bank imports anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SyncSourceKind {
    /// The bank's own connector (the default).
    #[default]
    Direct,
    /// The Enable Banking aggregator (PSD2).
    EnableBanking,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_queued_running_and_waiting_jobs_are_active() {
        assert!(SyncJobStatus::Queued.is_active());
        assert!(SyncJobStatus::Running.is_active());
        assert!(SyncJobStatus::NeedsUserAction.is_active());
        assert!(SyncJobStatus::Succeeded.is_terminal());
        assert!(SyncJobStatus::Failed.is_terminal());
    }

    #[test]
    fn only_a_user_action_may_interact() {
        assert!(SyncTriggerKind::UserInteractive.may_interact());
        assert!(!SyncTriggerKind::Scheduled.may_interact());
        assert!(!SyncTriggerKind::Mcp.may_interact());
    }
}
