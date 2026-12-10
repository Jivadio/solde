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
//!
//! Every change is published on the [`EventBus`] for the connection owner:
//! raised, answered, and expired (a challenge that stops waiting without an
//! answer: timed out, or its job stopped).

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use solde_connector_sdk::http::Url;
use solde_connector_sdk::{
    Challenge, ChallengeResponse, Interaction, InteractionError, LoginContext, SecretString,
};
use solde_core_domain::ConnectionId;
use solde_sync_facade::{ChallengeKind, ChallengeView, KeypadView, Requester, SyncEvent};
use tokio::sync::oneshot;

use crate::events::EventBus;

/// A challenge waiting for its owner.
struct Pending {
    connection: ConnectionId,
    /// The connection owner: the only member told about it.
    owner: Requester,
    kind: ChallengeKind,
    /// For a redirect challenge: the page the owner must open.
    url: Option<String>,
    /// For a keypad challenge: the keys to show.
    keypad: Option<KeypadView>,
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
    pub keypad: Option<KeypadView>,
}

/// Every 2FA challenge currently waiting, across all connections.
#[derive(Debug)]
pub struct ChallengeRegistry {
    pending: Mutex<BTreeMap<String, Pending>>,
    events: Arc<EventBus>,
    /// How long a challenge waits for its answer.
    timeout: Duration,
    /// Consent redirects registered before the connector asks for them,
    /// keyed by the SHA-256 of their single-use `state`. The `state` itself is
    /// never kept here: it only lives in the connector's redirect target.
    redirects: Mutex<BTreeMap<String, Redirect>>,
}

/// One consent redirect waiting for the bank to send the browser back.
struct Redirect {
    connection: ConnectionId,
    /// Connector manifest id, checked against the callback's path segment.
    connector_id: String,
    /// The exact URL the bank was given; the callback must come back there.
    callback_url: Url,
    expires_at: Instant,
    /// The challenge the connector raised, once it did.
    challenge_id: Option<String>,
}

impl fmt::Debug for Redirect {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The callback URL carries no secret today, but keep it out of logs.
        f.debug_struct("Redirect")
            .field("connection", &self.connection)
            .field("connector_id", &self.connector_id)
            .finish_non_exhaustive()
    }
}

impl Default for ChallengeRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl ChallengeRegistry {
    /// A registry with its own event bus and the SDK's five-minute timeout.
    pub fn new() -> Self {
        Self::with_events(Arc::new(EventBus::new()), LoginContext::DEFAULT_TIMEOUT)
    }

    /// A registry publishing on `events`, whose challenges wait `timeout`
    /// (consent redirects wait their own, longer timeout).
    pub fn with_events(events: Arc<EventBus>, timeout: Duration) -> Self {
        Self {
            pending: Mutex::new(BTreeMap::new()),
            events,
            timeout,
            redirects: Mutex::new(BTreeMap::new()),
        }
    }

    /// A [`Interaction`] bound to one connection and its owner.
    /// `redirect_timeout` is how long a consent page may stay open (a browser
    /// round trip through the bank is not an SMS code).
    pub fn for_connection(
        self: &Arc<Self>,
        connection: ConnectionId,
        owner: Requester,
        redirect_timeout: Duration,
    ) -> ConnectionChallenges {
        ConnectionChallenges {
            registry: Arc::clone(self),
            connection,
            owner,
            redirect_timeout,
        }
    }

    /// Remembers a consent redirect before `login` starts: the connector may
    /// ask for it a moment later, and the bank may send the browser back at
    /// any point after that.
    ///
    /// `state_hash` is the SHA-256 of the single-use `state` the app put in
    /// the redirect target; the state itself is not kept.
    pub fn register_redirect(
        &self,
        state_hash: String,
        connection: ConnectionId,
        connector_id: &str,
        callback_url: Url,
        ttl: Duration,
    ) {
        if let Ok(mut redirects) = self.redirects.lock() {
            // Opportunistic purge: an abandoned job may never clear its
            // entry, and nothing else would collect it.
            let now = Instant::now();
            redirects.retain(|_, entry| entry.expires_at > now);
            redirects.insert(
                state_hash,
                Redirect {
                    connection,
                    connector_id: connector_id.to_owned(),
                    callback_url,
                    expires_at: now + ttl,
                    challenge_id: None,
                },
            );
        }
    }

    /// Forgets every consent redirect of `connection`: the job is over, so a
    /// late callback has nothing left to answer.
    pub fn clear_redirects(&self, connection: ConnectionId) {
        if let Ok(mut redirects) = self.redirects.lock() {
            redirects.retain(|_, entry| entry.connection != connection);
        }
    }

    /// Links the redirect of `connection` to the challenge the connector just
    /// raised, so the callback can answer it. Returns whether one was waiting.
    ///
    /// One job runs per connection at a time, so at most one entry is
    /// unlinked for it.
    fn link_redirect(&self, connection: ConnectionId, challenge_id: &str) -> bool {
        let Ok(mut redirects) = self.redirects.lock() else {
            return false;
        };
        match redirects
            .values_mut()
            .find(|entry| entry.connection == connection && entry.challenge_id.is_none())
        {
            Some(entry) => {
                entry.challenge_id = Some(challenge_id.to_owned());
                true
            }
            None => false,
        }
    }

    /// The challenge a bank callback belongs to, and the URL it must have come
    /// back to. Single use: the registration is removed. `None` when the state
    /// is unknown, expired, already used, or belongs to another connector.
    pub fn resolve_redirect(&self, state_hash: &str, connector_id: &str) -> Option<(String, Url)> {
        let mut redirects = self.redirects.lock().ok()?;
        // Only consume the registration once there is a challenge to answer:
        // a callback that arrives before the connector asked would otherwise
        // silently drop the state.
        let challenge_id = {
            let entry = redirects.get(state_hash)?;
            if entry.expires_at <= Instant::now() {
                // Expired: forget it now rather than on the next purge.
                redirects.remove(state_hash);
                return None;
            }
            if entry.connector_id != connector_id {
                return None;
            }
            entry.challenge_id.clone()?
        };
        let entry = redirects.remove(state_hash)?;
        Some((challenge_id, entry.callback_url))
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
                keypad: entry.keypad.clone(),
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
            Some(entry) => {
                let delivered = entry.answer.send(response).is_ok();
                if delivered {
                    self.events.publish(
                        entry.owner,
                        SyncEvent::ChallengeAnswered {
                            connection: entry.connection,
                            challenge_id: challenge_id.to_owned(),
                        },
                    );
                }
                delivered
            }
            None => false,
        }
    }

    fn register(
        &self,
        connection: ConnectionId,
        owner: Requester,
        kind: ChallengeKind,
        url: Option<String>,
        keypad: Option<KeypadView>,
        timeout: Duration,
    ) -> Registered<'_> {
        let id = uuid::Uuid::now_v7().to_string();
        let (answer, receiver) = oneshot::channel();
        let view = ChallengeView {
            challenge_id: id.clone(),
            connection,
            kind,
            url: url.clone(),
            keypad: keypad.clone(),
        };
        if let Ok(mut pending) = self.pending.lock() {
            pending.insert(
                id.clone(),
                Pending {
                    connection,
                    owner,
                    kind,
                    url,
                    keypad,
                    answer,
                },
            );
        }
        // Published once the challenge can be answered, so a client reacting
        // to the event at once finds it.
        self.events.publish(owner, SyncEvent::ChallengeRaised(view));
        Registered {
            registry: self,
            id,
            connection,
            receiver,
            timeout,
        }
    }
}

/// One registered challenge, removed when it is answered or abandoned.
struct Registered<'a> {
    registry: &'a ChallengeRegistry,
    id: String,
    /// Known here, not read back from `pending`: answering removes the
    /// pending entry before this guard drops.
    connection: ConnectionId,
    receiver: oneshot::Receiver<ChallengeResponse>,
    timeout: Duration,
}

impl Registered<'_> {
    /// The id the owner must answer with.
    fn id(&self) -> &str {
        &self.id
    }

    /// Waits for the answer, up to this challenge's timeout.
    ///
    /// The registry sets it per kind (five minutes for a code, the engine's
    /// `redirect_timeout` for a consent page). `LoginContext::challenge`
    /// already wraps this call in the context's own timeout, so the shorter of
    /// the two wins: keep both in step when changing one.
    async fn wait(mut self) -> Result<ChallengeResponse, InteractionError> {
        let outcome = tokio::time::timeout(self.timeout, &mut self.receiver).await;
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
        // never outlives the wait. Still there means nobody answered it. Only
        // the consent redirect *linked to this challenge* goes with it: an
        // earlier challenge (an OTP, say) must not cancel the redirect the
        // connector raises next; an unlinked one belongs to the job.
        let expired = self
            .registry
            .pending
            .lock()
            .ok()
            .and_then(|mut pending| pending.remove(&self.id));
        if let Ok(mut redirects) = self.registry.redirects.lock() {
            redirects.retain(|_, redirect| {
                !(redirect.connection == self.connection
                    && redirect.challenge_id.as_deref() == Some(self.id.as_str()))
            });
        }
        if let Some(entry) = expired {
            self.registry.events.publish(
                entry.owner,
                SyncEvent::ChallengeExpired {
                    connection: entry.connection,
                    challenge_id: self.id.clone(),
                },
            );
        }
    }
}

/// The [`Interaction`] one interactive job gets: every challenge it asks is
/// surfaced to the connection owner and waits for their answer.
pub struct ConnectionChallenges {
    registry: Arc<ChallengeRegistry>,
    connection: ConnectionId,
    owner: Requester,
    redirect_timeout: Duration,
}

impl ConnectionChallenges {
    pub fn connection(&self) -> ConnectionId {
        self.connection
    }
}

#[async_trait::async_trait]
impl Interaction for ConnectionChallenges {
    async fn challenge(&self, challenge: Challenge) -> Result<ChallengeResponse, InteractionError> {
        // The facade carries codes, approvals, keypads and consent pages:
        // anything else cannot be answered, so it is refused rather than left
        // hanging.
        let (kind, url, keypad) = match &challenge {
            Challenge::Otp { .. } => (ChallengeKind::OneTimeCode, None, None),
            Challenge::AppValidation { .. } => (ChallengeKind::AppApproval, None, None),
            Challenge::Keypad { keys, columns, .. } => (
                ChallengeKind::Keypad,
                None,
                Some(KeypadView {
                    keys: keys.clone(),
                    columns: *columns,
                }),
            ),
            // The consent page is public; it is shown to the owner as is.
            Challenge::Redirect { url, .. } => (ChallengeKind::Redirect, Some(url.clone()), None),
            _ => return Err(InteractionError::Cancelled),
        };
        // A consent page stays open much longer than an SMS code.
        let timeout = match kind {
            ChallengeKind::Redirect => self.redirect_timeout,
            _ => self.registry.timeout,
        };
        let registered =
            self.registry
                .register(self.connection, self.owner, kind, url, keypad, timeout);
        if kind == ChallengeKind::Redirect
            && !self
                .registry
                .link_redirect(self.connection, registered.id())
        {
            // No target was registered for this job: the answer could never
            // reach us, so refuse rather than leave the owner waiting.
            return Err(InteractionError::Cancelled);
        }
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
        ChallengeKind::AppApproval => {
            drop(zeroize::Zeroizing::new(text));
            ChallengeResponse::Validated
        }
        ChallengeKind::Keypad => {
            // Six clicked positions, as a string of digits: the bank page
            // receives them, the digits of the code never travel.
            let text = zeroize::Zeroizing::new(text);
            if text.len() != 6 || !text.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            let positions = text.bytes().map(|byte| byte - b'0').collect::<Vec<u8>>();
            ChallengeResponse::Positions(zeroize::Zeroizing::new(positions))
        }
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

    fn owner() -> Requester {
        Requester {
            user: solde_core_domain::UserId::from_u128(1),
            household: solde_core_domain::HouseholdId::from_u128(2),
        }
    }

    #[test]
    fn a_keypad_answer_is_six_positions() {
        let parsed = response(ChallengeKind::Keypad, "409271".to_owned()).expect("parsed");
        match parsed {
            ChallengeResponse::Positions(positions) => {
                assert_eq!(&positions[..], &[4, 0, 9, 2, 7, 1]);
            }
            _ => panic!("expected keypad positions"),
        }
        assert!(response(ChallengeKind::Keypad, "40927".to_owned()).is_none());
        assert!(response(ChallengeKind::Keypad, "40927a".to_owned()).is_none());
        assert!(response(ChallengeKind::Keypad, String::new()).is_none());
    }

    #[tokio::test]
    async fn a_challenge_is_waiting_until_answered() {
        let registry = Arc::new(ChallengeRegistry::new());
        let interaction = registry.for_connection(connection(), owner(), Duration::from_secs(60));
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
    async fn events_follow_the_challenge_and_an_unanswered_one_expires() {
        let events = Arc::new(EventBus::new());
        let mut stream = events.subscribe(owner());
        let registry = Arc::new(ChallengeRegistry::with_events(
            Arc::clone(&events),
            Duration::from_millis(50),
        ));
        let interaction = registry.for_connection(connection(), owner(), Duration::from_secs(60));
        let result = interaction
            .challenge(Challenge::Otp {
                label: "Code".to_owned(),
            })
            .await;
        assert_eq!(result.err(), Some(InteractionError::Timeout));
        let Some(SyncEvent::ChallengeRaised(raised)) = stream.recv().await else {
            panic!("the challenge is announced first");
        };
        assert_eq!(raised.kind, ChallengeKind::OneTimeCode);
        assert_eq!(
            stream.recv().await,
            Some(SyncEvent::ChallengeExpired {
                connection: connection(),
                challenge_id: raised.challenge_id,
            })
        );
        assert!(registry.waiting(connection()).is_none());
    }

    #[tokio::test]
    async fn a_redirect_challenge_carries_its_page() {
        let registry = Arc::new(ChallengeRegistry::new());
        // A consent challenge only exists for a job with a registered target.
        registry.register_redirect(
            "hash".to_owned(),
            connection(),
            "demo",
            Url::parse("https://app.invalid/callback").expect("URL"),
            Duration::from_secs(60),
        );
        let interaction = registry.for_connection(connection(), owner(), Duration::from_secs(60));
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
        let interaction = registry.for_connection(connection(), owner(), Duration::from_secs(60));
        let result = interaction
            .challenge(Challenge::Choice {
                label: "Pick".to_owned(),
                options: vec!["a".to_owned()],
            })
            .await;
        assert_eq!(result.err(), Some(InteractionError::Cancelled));
    }

    #[tokio::test]
    async fn a_consent_redirect_resolves_once_and_only_for_its_connector() {
        let registry = Arc::new(ChallengeRegistry::new());
        let callback =
            Url::parse("https://solde.invalid/api/v1/connectors/demo/callback").expect("URL");
        registry.register_redirect(
            "state-hash".to_owned(),
            connection(),
            "demo",
            callback.clone(),
            Duration::from_secs(60),
        );
        // Nothing to answer until the connector raises the challenge.
        assert!(registry.resolve_redirect("state-hash", "demo").is_none());

        let interaction = registry.for_connection(connection(), owner(), Duration::from_secs(60));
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
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let waiting = registry.waiting(connection()).expect("waiting");
        assert_eq!(waiting.kind, ChallengeKind::Redirect);

        // Another connector, or a state nobody registered, answers nothing.
        assert!(registry.resolve_redirect("state-hash", "other").is_none());
        assert!(registry.resolve_redirect("unknown", "demo").is_none());

        let (challenge_id, expected) = registry
            .resolve_redirect("state-hash", "demo")
            .expect("resolved");
        assert_eq!(challenge_id, waiting.id);
        assert_eq!(expected, callback);
        // Single use: the second callback finds nothing.
        assert!(registry.resolve_redirect("state-hash", "demo").is_none());

        assert!(registry.answer(
            &challenge_id,
            ChallengeResponse::Redirected {
                callback_url: SecretString::new("https://solde.invalid/callback?code=x".to_owned()),
            }
        ));
        let answer = waiter.await.expect("task").expect("answer");
        assert!(matches!(answer, ChallengeResponse::Redirected { .. }));
    }

    #[tokio::test]
    async fn an_expired_or_cleared_consent_redirect_is_refused() {
        let registry = Arc::new(ChallengeRegistry::new());
        let callback =
            Url::parse("https://solde.invalid/api/v1/connectors/demo/callback").expect("URL");

        // Expired before the connector even asks.
        registry.register_redirect(
            "expired".to_owned(),
            connection(),
            "demo",
            callback.clone(),
            Duration::ZERO,
        );
        assert!(registry.resolve_redirect("expired", "demo").is_none());

        // Linked, then dropped when the job ends.
        registry.register_redirect(
            "cleared".to_owned(),
            connection(),
            "demo",
            callback,
            Duration::from_secs(60),
        );
        let interaction = registry.for_connection(connection(), owner(), Duration::from_secs(60));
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
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        registry.clear_redirects(connection());
        assert!(registry.resolve_redirect("cleared", "demo").is_none());
        waiter.abort();
    }

    #[tokio::test]
    async fn an_unanswered_challenge_does_not_cancel_the_consent_that_follows() {
        let registry = Arc::new(ChallengeRegistry::new());
        let callback =
            Url::parse("https://solde.invalid/api/v1/connectors/demo/callback").expect("URL");
        registry.register_redirect(
            "hash".to_owned(),
            connection(),
            "demo",
            callback,
            Duration::from_secs(60),
        );

        // First a code, left unanswered: its future is dropped, which is what
        // a timeout or an abandoned job does.
        let interaction = registry.for_connection(connection(), owner(), Duration::from_secs(60));
        let otp = tokio::spawn(async move {
            interaction
                .challenge(Challenge::Otp {
                    label: "Code".to_owned(),
                })
                .await
        });
        for _ in 0..100 {
            if registry.waiting(connection()).is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let waiting = registry.waiting(connection()).expect("code challenge");
        otp.abort();
        assert!(otp.await.is_err(), "the challenge ends unanswered");
        assert!(
            registry.waiting(connection()).is_none(),
            "the abandoned challenge is gone: {}",
            waiting.id
        );

        // The consent raised next must still find its registration. Poll: the
        // pending entry appears a moment before it is linked to the state, and
        // a callback arriving in that window is refused by design.
        let interaction = registry.for_connection(connection(), owner(), Duration::from_secs(60));
        let redirect = tokio::spawn(async move {
            interaction
                .challenge(Challenge::Redirect {
                    label: "Consent".to_owned(),
                    url: "https://bank.invalid/consent".to_owned(),
                })
                .await
        });
        let mut resolved = None;
        for _ in 0..100 {
            if let Some(consent) = registry.resolve_redirect("hash", "demo") {
                resolved = Some(consent);
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(
            resolved.is_some(),
            "an earlier challenge must not cancel the consent that follows"
        );
        redirect.abort();
        // Awaiting the cancelled task proves its guard dropped.
        assert!(redirect.await.is_err(), "the aborted task ends");
        assert!(registry.waiting(connection()).is_none());
    }
}
