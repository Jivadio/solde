// SPDX-License-Identifier: AGPL-3.0-or-later
//! The in-process sync event bus behind [`SyncEvents`].
//!
//! Every event is published for one member, the owner of the connection it
//! is about, and only that member's subscriptions receive it. Events carry
//! ids, kinds and statuses only (see [`SyncEvent`]), never a secret.
//!
//! The bus is a bounded broadcast channel: a subscriber that falls more than
//! [`EVENT_BUFFER`] events behind gets [`SyncEvent::Lagged`] and should read
//! the current state again. Nothing is persisted; a client that reconnects
//! reads the state through the regular routes.
//!
//! [`EventBus::close`] ends every subscription (the server calls it on
//! shutdown, so open event streams do not hold the process).

use std::sync::Mutex;

use solde_core_domain::{HouseholdId, UserId};
use solde_sync_facade::{EventStream, Requester, SyncEvent};
use tokio::sync::broadcast;

/// How many events the bus keeps for a slow subscriber.
pub const EVENT_BUFFER: usize = 256;

/// One published event and the member it is for.
#[derive(Debug, Clone)]
struct Routed {
    user: UserId,
    household: HouseholdId,
    event: SyncEvent,
}

/// The process-wide event bus.
#[derive(Debug)]
pub struct EventBus {
    /// `None` once closed.
    sender: Mutex<Option<broadcast::Sender<Routed>>>,
}

impl Default for EventBus {
    fn default() -> Self {
        Self::new()
    }
}

impl EventBus {
    pub fn new() -> Self {
        let (sender, _) = broadcast::channel(EVENT_BUFFER);
        Self {
            sender: Mutex::new(Some(sender)),
        }
    }

    /// Publishes `event` for `owner` only. Without subscribers, or once the
    /// bus is closed, it is dropped.
    pub fn publish(&self, owner: Requester, event: SyncEvent) {
        if let Ok(sender) = self.sender.lock()
            && let Some(sender) = sender.as_ref()
        {
            // An error only means nobody listens right now.
            let _ = sender.send(Routed {
                user: owner.user,
                household: owner.household,
                event,
            });
        }
    }

    /// A subscription to `requester`'s events, from now on. On a closed bus
    /// it ends at once.
    pub fn subscribe(&self, requester: Requester) -> Subscription {
        let receiver = match self.sender.lock().ok().and_then(|s| s.as_ref().cloned()) {
            Some(sender) => sender.subscribe(),
            // A channel whose sender is already gone: `recv` says closed.
            None => broadcast::channel(1).1,
        };
        Subscription {
            requester,
            receiver,
        }
    }

    /// Ends every subscription, now and later. Publishing becomes a no-op.
    pub fn close(&self) {
        if let Ok(mut sender) = self.sender.lock() {
            sender.take();
        }
    }
}

/// One member's subscription.
pub struct Subscription {
    requester: Requester,
    receiver: broadcast::Receiver<Routed>,
}

impl Subscription {
    /// The next event for this member, [`SyncEvent::Lagged`] after a gap, or
    /// `None` once the bus is gone.
    pub async fn recv(&mut self) -> Option<SyncEvent> {
        loop {
            match self.receiver.recv().await {
                Ok(routed)
                    if routed.user == self.requester.user
                        && routed.household == self.requester.household =>
                {
                    return Some(routed.event);
                }
                Ok(_) => {}
                Err(broadcast::error::RecvError::Lagged(_)) => return Some(SyncEvent::Lagged),
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    }
}

impl EventStream for Subscription {
    fn next(
        &mut self,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<SyncEvent>> + Send + '_>> {
        Box::pin(self.recv())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use solde_core_domain::ConnectionId;

    fn member(n: u128) -> Requester {
        Requester {
            user: UserId::from_u128(n),
            household: HouseholdId::from_u128(100),
        }
    }

    #[tokio::test]
    async fn a_member_only_receives_their_own_events() {
        let bus = EventBus::new();
        let mut alice = bus.subscribe(member(1));
        let mut bob = bus.subscribe(member(2));
        bus.publish(
            member(2),
            SyncEvent::SourceRecovered {
                connection: ConnectionId::from_u128(7),
            },
        );
        bus.publish(
            member(1),
            SyncEvent::SourceRecovered {
                connection: ConnectionId::from_u128(8),
            },
        );
        assert_eq!(
            alice.recv().await,
            Some(SyncEvent::SourceRecovered {
                connection: ConnectionId::from_u128(8)
            })
        );
        assert_eq!(
            bob.recv().await,
            Some(SyncEvent::SourceRecovered {
                connection: ConnectionId::from_u128(7)
            })
        );
    }

    #[tokio::test]
    async fn closing_ends_every_subscription() {
        let bus = EventBus::new();
        let mut alice = bus.subscribe(member(1));
        bus.close();
        assert_eq!(alice.recv().await, None);
        assert_eq!(bus.subscribe(member(1)).recv().await, None);
    }

    #[tokio::test]
    async fn a_slow_subscriber_is_told_it_lagged() {
        let bus = EventBus::new();
        let mut alice = bus.subscribe(member(1));
        for n in 0..(EVENT_BUFFER as u128 + 10) {
            bus.publish(
                member(1),
                SyncEvent::SourceRecovered {
                    connection: ConnectionId::from_u128(n),
                },
            );
        }
        assert_eq!(alice.recv().await, Some(SyncEvent::Lagged));
        assert!(alice.recv().await.is_some(), "then the stream goes on");
    }
}
