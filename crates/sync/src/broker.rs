// SPDX-License-Identifier: AGPL-3.0-or-later
//! In-memory 2FA challenge broker.
//!
//! The engine hands a connector an [`Interaction`] bound to one connection.
//! When the connector asks for a code or an app approval, the broker parks
//! the request under a fresh id and waits for the connection owner to answer
//! through [`ChallengeIntake`](solde_sync_facade::ChallengeIntake).
//!
//! Only an interactive job of the connection owner ever gets here: scheduled
//! and MCP-triggered jobs run with [`LoginContext::unattended`], which refuses
//! every challenge before it reaches this broker.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, Mutex};

use solde_connector_sdk::{
    Challenge, ChallengeResponse, Interaction, InteractionError, LoginContext, SecretString,
};
use solde_core_domain::ConnectionId;
use solde_sync_facade::ChallengeKind;
use tokio::sync::oneshot;

/// A challenge waiting for its owner.
struct Pending {
    connection: ConnectionId,
    kind: ChallengeKind,
    answer: oneshot::Sender<ChallengeResponse>,
}

impl fmt::Debug for Pending {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The sender holds no secret, but keep the map out of logs anyway.
        f.debug_struct("Pending")
            .field("connection", &self.connection)
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

/// Every 2FA challenge currently waiting, across all connections.
#[derive(Debug, Default)]
pub struct ChallengeRegistry {
    pending: Mutex<BTreeMap<String, Pending>>,
}

impl ChallengeRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// A [`Interaction`] bound to one connection.
    pub fn for_connection(self: &Arc<Self>, connection: ConnectionId) -> ConnectionChallenges {
        ConnectionChallenges {
            registry: Arc::clone(self),
            connection,
        }
    }

    /// The challenge waiting on `connection`, if any: its id and kind.
    pub fn waiting(&self, connection: ConnectionId) -> Option<(String, ChallengeKind)> {
        let pending = self.pending.lock().ok()?;
        pending
            .iter()
            .find(|(_, entry)| entry.connection == connection)
            .map(|(id, entry)| (id.clone(), entry.kind))
    }

    /// The connection a challenge belongs to, for the ownership check.
    pub fn connection_of(&self, challenge_id: &str) -> Option<ConnectionId> {
        let pending = self.pending.lock().ok()?;
        pending.get(challenge_id).map(|entry| entry.connection)
    }

    /// Delivers an answer. Returns whether the challenge was still waiting.
    pub fn answer(&self, challenge_id: &str, response: ChallengeResponse) -> bool {
        let removed = self
            .pending
            .lock()
            .ok()
            .and_then(|mut pending| pending.remove(challenge_id));
        match removed {
            Some(entry) => entry.answer.send(response).is_ok(),
            None => false,
        }
    }

    fn register(&self, connection: ConnectionId, kind: ChallengeKind) -> Registered<'_> {
        let id = uuid::Uuid::now_v7().to_string();
        let (answer, receiver) = oneshot::channel();
        if let Ok(mut pending) = self.pending.lock() {
            pending.insert(
                id.clone(),
                Pending {
                    connection,
                    kind,
                    answer,
                },
            );
        }
        Registered {
            registry: self,
            id,
            receiver,
        }
    }
}

/// One registered challenge, removed when it is answered or abandoned.
struct Registered<'a> {
    registry: &'a ChallengeRegistry,
    id: String,
    receiver: oneshot::Receiver<ChallengeResponse>,
}

impl Registered<'_> {
    /// The id the owner must answer with.
    fn id(&self) -> &str {
        &self.id
    }

    /// Waits for the answer, up to the SDK's challenge timeout.
    async fn wait(mut self) -> Result<ChallengeResponse, InteractionError> {
        let outcome = tokio::time::timeout(LoginContext::DEFAULT_TIMEOUT, &mut self.receiver).await;
        match outcome {
            Ok(Ok(answer)) => Ok(answer),
            // The sender was dropped: the owner never answers.
            Ok(Err(_)) => Err(InteractionError::Cancelled),
            Err(_) => Err(InteractionError::Timeout),
        }
    }
}

impl Drop for Registered<'_> {
    fn drop(&mut self) {
        // Answered, timed out or abandoned (its job was aborted): the entry
        // never outlives the wait.
        if let Ok(mut pending) = self.registry.pending.lock() {
            pending.remove(&self.id);
        }
    }
}

/// The [`Interaction`] one interactive job gets: every challenge it asks is
/// surfaced to the connection owner and waits for their answer.
pub struct ConnectionChallenges {
    registry: Arc<ChallengeRegistry>,
    connection: ConnectionId,
}

impl ConnectionChallenges {
    pub fn connection(&self) -> ConnectionId {
        self.connection
    }
}

#[async_trait::async_trait]
impl Interaction for ConnectionChallenges {
    async fn challenge(&self, challenge: Challenge) -> Result<ChallengeResponse, InteractionError> {
        // The facade only carries codes and approvals today: anything else
        // cannot be answered, so it is refused rather than left hanging.
        let kind = match &challenge {
            Challenge::Otp { .. } => ChallengeKind::OneTimeCode,
            Challenge::AppValidation { .. } => ChallengeKind::AppApproval,
            _ => return Err(InteractionError::Cancelled),
        };
        let registered = self.registry.register(self.connection, kind);
        tracing::info!(
            challenge = registered.id(),
            ?kind,
            "waiting for the connection owner"
        );
        registered.wait().await
    }
}

/// The answer to send for one kind of challenge: the text for a code, and
/// nothing for an approval.
pub(crate) fn response(kind: ChallengeKind, text: String) -> ChallengeResponse {
    match kind {
        ChallengeKind::OneTimeCode => ChallengeResponse::Code(SecretString::new(text)),
        ChallengeKind::AppApproval => ChallengeResponse::Validated,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use solde_core_domain::ConnectionId;

    fn connection() -> ConnectionId {
        ConnectionId::from_u128(0x1234)
    }

    #[tokio::test]
    async fn a_challenge_is_waiting_until_answered() {
        let registry = Arc::new(ChallengeRegistry::new());
        let interaction = registry.for_connection(connection());
        let waiter = tokio::spawn(async move {
            interaction
                .challenge(Challenge::Otp {
                    label: "Code".to_owned(),
                })
                .await
        });
        // Let the task register its challenge.
        for _ in 0..100 {
            if registry.waiting(connection()).is_some() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        let (id, kind) = registry.waiting(connection()).expect("waiting");
        assert_eq!(kind, ChallengeKind::OneTimeCode);
        assert_eq!(registry.connection_of(&id), Some(connection()));
        assert!(registry.answer(&id, response(kind, "123456".to_owned())));
        let answer = waiter.await.expect("task").expect("answer");
        assert!(matches!(answer, ChallengeResponse::Code(_)));
        assert!(registry.waiting(connection()).is_none());
    }

    #[tokio::test]
    async fn an_unanswerable_challenge_is_refused() {
        let registry = Arc::new(ChallengeRegistry::new());
        let interaction = registry.for_connection(connection());
        let result = interaction
            .challenge(Challenge::Choice {
                label: "Pick".to_owned(),
                options: vec!["a".to_owned()],
            })
            .await;
        assert_eq!(result.err(), Some(InteractionError::Cancelled));
    }
}
