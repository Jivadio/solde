// SPDX-License-Identifier: AGPL-3.0-or-later
//! A thin layer over the SDK [`WsClient`]: the `connect`/`sub`/`unsub`
//! framing, the delta decoding, and one call per subscription that waits for
//! its answer.

use std::collections::BTreeMap;

use serde_json::{Value, json};
use solde_connector_sdk::ConnectorError;
use solde_connector_sdk::ws::{WsClient, WsConnection, WsMessage, WsRequest};

use crate::protocol::{self, FrameCode, MAX_FRAMES_PER_ANSWER, WS_CONNECT_ID};

/// One decoded frame, addressed to a subscription.
pub enum Update {
    /// `A` or `D`: a payload for this subscription.
    Data { subscription: String, value: Value },
    /// `C`: the server is done with this subscription.
    Complete { subscription: String },
    /// `E`: the subscription failed.
    Failed { subscription: String },
}

/// One open WebSocket, with the state the protocol needs.
pub struct WsSession {
    connection: Box<dyn WsConnection>,
    next_subscription: u64,
    /// Last payload of each subscription, for `D` (delta) frames.
    previous: BTreeMap<String, String>,
}

impl WsSession {
    /// Opens the cookie-authenticated `wss://` connection and runs the
    /// handshake. The SDK refuses anything but `wss://`.
    pub async fn open(
        client: &WsClient,
        cookies: &str,
        locale: &str,
    ) -> Result<Self, ConnectorError> {
        let request = WsRequest::new(protocol::ws_url()?)
            .header("cookie", cookies)
            .header("origin", protocol::WS_ORIGIN);
        let connection = client.connect(request).await?;
        let mut session = Self {
            connection,
            next_subscription: 0,
            previous: BTreeMap::new(),
        };
        session.handshake(locale).await?;
        Ok(session)
    }

    async fn handshake(&mut self, locale: &str) -> Result<(), ConnectorError> {
        let message = json!({
            "locale": locale,
            "platformId": "webtrading",
            "platformVersion": "chrome - 94.0.4606",
            "clientId": "app.traderepublic.com",
            "clientVersion": "5582",
        });
        self.connection
            .send(WsMessage::text(format!(
                "connect {WS_CONNECT_ID} {message}"
            )))
            .await?;
        // Never echo the reply: a failed handshake answers HTML, and echoing
        // it would put bank data in an error. The server may append its id
        // (`connected 7`), so only the first word is checked.
        match self.connection.recv().await? {
            Some(WsMessage::Text(text)) if text.split_whitespace().next() == Some("connected") => {
                Ok(())
            }
            _ => Err(ConnectorError::broken(
                "unexpected WebSocket handshake reply",
            )),
        }
    }

    pub async fn subscribe(&mut self, topic: Value) -> Result<String, ConnectorError> {
        self.next_subscription += 1;
        let id = self.next_subscription.to_string();
        self.connection
            .send(WsMessage::text(format!("sub {id} {topic}")))
            .await?;
        Ok(id)
    }

    /// Ends a subscription, so its remaining frames never reach a later read.
    pub async fn unsubscribe(&mut self, id: &str) -> Result<(), ConnectorError> {
        self.previous.remove(id);
        self.connection
            .send(WsMessage::text(format!("unsub {id}")))
            .await
    }

    /// The next update. `None` only once the connection is closed: frames the
    /// protocol does not know (a keep-alive, a binary frame) are skipped here,
    /// never mistaken for a close. Skipped frames count against
    /// [`MAX_FRAMES_PER_ANSWER`], so a stream that never yields an update is
    /// bounded too.
    pub async fn next_update(&mut self) -> Result<Option<Update>, ConnectorError> {
        for _ in 0..MAX_FRAMES_PER_ANSWER {
            let Some(message) = self.connection.recv().await? else {
                return Ok(None);
            };
            let WsMessage::Text(text) = message else {
                // The bank sends text for data; a binary frame is not ours.
                continue;
            };
            let Some(frame) = protocol::parse_frame(&text) else {
                // An unknown frame is ignored, not fatal: the frontend does
                // the same.
                continue;
            };
            return match frame.code {
                FrameCode::Answer => {
                    self.previous
                        .insert(frame.subscription.clone(), frame.payload.clone());
                    Ok(Some(Update::Data {
                        subscription: frame.subscription,
                        value: parse_json(&frame.payload)?,
                    }))
                }
                FrameCode::Delta => {
                    let previous = self
                        .previous
                        .get(&frame.subscription)
                        .map(String::as_str)
                        .unwrap_or_default();
                    let merged = protocol::apply_delta(previous, &frame.payload);
                    self.previous
                        .insert(frame.subscription.clone(), merged.clone());
                    Ok(Some(Update::Data {
                        subscription: frame.subscription,
                        value: parse_json(&merged)?,
                    }))
                }
                FrameCode::Complete => Ok(Some(Update::Complete {
                    subscription: frame.subscription,
                })),
                FrameCode::Error => Ok(Some(Update::Failed {
                    subscription: frame.subscription,
                })),
            };
        }
        Err(ConnectorError::broken("too many frames without an update"))
    }

    /// Waits for the answer to `id`, ignoring other subscriptions' frames.
    /// `Ok(None)` when the server completes the subscription without data.
    pub async fn answer(&mut self, id: &str) -> Result<Option<Value>, ConnectorError> {
        for _ in 0..MAX_FRAMES_PER_ANSWER {
            let Some(event) = self.next_update().await? else {
                return Err(ConnectorError::broken(
                    "the WebSocket closed before the subscription answered",
                ));
            };
            match event {
                Update::Data {
                    subscription,
                    value,
                } if subscription == id => return Ok(Some(value)),
                Update::Complete { subscription } if subscription == id => return Ok(None),
                Update::Failed { subscription } if subscription == id => {
                    return Err(ConnectorError::broken("the bank refused the subscription"));
                }
                _ => {}
            }
        }
        Err(ConnectorError::broken(
            "too many frames before the subscription answered",
        ))
    }

    pub async fn close(&mut self) {
        // A close failure changes nothing: the connection is dropped anyway.
        let _ = self.connection.close().await;
    }
}

fn parse_json(payload: &str) -> Result<Value, ConnectorError> {
    if payload.trim().is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_str(payload)
        .map_err(|_| ConnectorError::broken("unexpected WebSocket payload"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use solde_connector_sdk::async_trait;

    /// A connection that only sends keep-alives: the protocol ignores them,
    /// but they must not let `next_update` loop forever.
    struct KeepAlive;

    #[async_trait]
    impl WsConnection for KeepAlive {
        async fn send(&mut self, _message: WsMessage) -> Result<(), ConnectorError> {
            Ok(())
        }

        async fn recv(&mut self) -> Result<Option<WsMessage>, ConnectorError> {
            Ok(Some(WsMessage::Text("keep-alive".to_owned())))
        }

        async fn close(&mut self) -> Result<(), ConnectorError> {
            Ok(())
        }
    }

    #[test]
    fn a_stream_of_ignored_frames_is_bounded() {
        let mut session = WsSession {
            connection: Box::new(KeepAlive),
            next_subscription: 0,
            previous: BTreeMap::new(),
        };
        let result = solde_connector_sdk::testkit::block_on(session.next_update());
        assert!(
            matches!(result, Err(ConnectorError::Broken { .. })),
            "an endless stream of ignored frames must end in an error"
        );
    }
}
