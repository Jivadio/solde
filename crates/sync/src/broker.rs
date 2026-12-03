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
    /// For a redirect challenge: the page the owner must open.
    url: Option<String>,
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

/// A challenge waiting on one connection, as the facade shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaitingChallenge {
    pub id: String,
    pub kind: ChallengeKind,
    pub url: Option<String>,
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

    /// The challenge waiting on `connection`, if any.
    pub fn waiting(&self, connection: ConnectionId) -> Option<WaitingChallenge> {
        let pending = self.pending.lock().ok()?;
        pending
            .iter()
            .find(|(_, entry)| entry.connection == connection)
            .map(|(id, entry)| WaitingChallenge {
                id: id.clone(),
                kind: entry.kind,
                url: entry.url.clone(),
            })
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

    fn register(
        &self,
        connection: ConnectionId,
        kind: ChallengeKind,
        url: Option<String>,
    ) -> Registered<'_> {
        let id = uuid::Uuid::now_v7().to_string();
        let (answer, receiver) = oneshot::channel();
        if let Ok(mut pending) = self.pending.lock() {
            pending.insert(
                id.clone(),
                Pending {
                    connection,
                    kind,
                    url,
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
        // The facade carries codes, approvals and consent pages: anything
        // else cannot be answered, so it is refused rather than left hanging.
        let (kind, url) = match &challenge {
            Challenge::Otp { .. } => (ChallengeKind::OneTimeCode, None),
            Challenge::AppValidation { .. } => (ChallengeKind::AppApproval, None),
            // The consent page is public; it is shown to the owner as is.
            Challenge::Redirect { url, .. } => (ChallengeKind::Redirect, Some(url.clone())),
            _ => return Err(InteractionError::Cancelled),
        };
        let registered = self.registry.register(self.connection, kind, url);
        tracing::info!(
            challenge = registered.id(),
            ?kind,
            "waiting for the connection owner"
        );
        registered.wait().await
    }
}

/// The answer to send for one kind of challenge: the text for a code, the
/// callback URL for a consent page, and nothing for an approval. `None` for a
/// kind this build does not know (it never registers one).
pub(crate) fn response(kind: ChallengeKind, text: String) -> Option<ChallengeResponse> {
    Some(match kind {
        ChallengeKind::OneTimeCode => ChallengeResponse::Code(SecretString::new(text)),
        ChallengeKind::AppApproval => ChallengeResponse::Validated,
        ChallengeKind::Redirect => ChallengeResponse::Redirected {
            callback_url: SecretString::new(text),
        },
        _ => {
            // A kind this build does not know: never keep the answer.
            drop(zeroize::Zeroizing::new(text));
            return None;
        }
    })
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
        let waiting = registry.waiting(connection()).expect("waiting");
        assert_eq!(waiting.kind, ChallengeKind::OneTimeCode);
        assert_eq!(waiting.url, None);
        assert_eq!(registry.connection_of(&waiting.id), Some(connection()));
        assert!(registry.answer(
            &waiting.id,
            response(waiting.kind, "123456".to_owned()).expect("a known kind")
        ));
        let answer = waiter.await.expect("task").expect("answer");
        assert!(matches!(answer, ChallengeResponse::Code(_)));
        assert!(registry.waiting(connection()).is_none());
    }

    #[tokio::test]
    async fn a_redirect_challenge_carries_its_page() {
        let registry = Arc::new(ChallengeRegistry::new());
        let interaction = registry.for_connection(connection());
        let waiter = tokio::spawn(async move {
            interaction
                .challenge(Challenge::Redirect {
                    label: "Consent".to_owned(),
                    url: "https://bank.invalid/consent".to_owned(),
                })
                .await
        });
        for _ in 0..100 {
            if registry.waiting(connection()).is_some() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        let waiting = registry.waiting(connection()).expect("waiting");
        assert_eq!(waiting.kind, ChallengeKind::Redirect);
        assert_eq!(waiting.url.as_deref(), Some("https://bank.invalid/consent"));
        let callback = "https://app.invalid/callback?code=c&state=s";
        assert!(registry.answer(
            &waiting.id,
            response(waiting.kind, callback.to_owned()).expect("a known kind")
        ));
        let answer = waiter.await.expect("task").expect("answer");
        let ChallengeResponse::Redirected { callback_url } = answer else {
            panic!("a redirect challenge is answered with the callback URL");
        };
        assert_eq!(callback_url.expose(), callback);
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
