// SPDX-License-Identifier: AGPL-3.0-or-later
//! A thin layer over [`WsClient`]: the `connect`/`sub`/`unsub` framing, the
//! delta decoding, and one call per subscription that waits for its answer.

use std::collections::BTreeMap;
use std::time::Duration;

use serde_json::{Value, json};
use solde_connector_sdk::ws::{WsClient, WsConnection, WsMessage, WsRequest};

use crate::error::{Error, Result};
use crate::protocol::{self, FrameCode, WS_CONNECT_ID};

/// One decoded frame, addressed to a subscription.
pub enum Event {
    /// `A` or `D`: a payload for this subscription.
    Data { subscription: String, value: Value },
    /// `C`: the server is done with this subscription.
    Complete { subscription: String },
    /// `E`: the subscription failed, with the server's own message.
    Failed {
        subscription: String,
        detail: String,
    },
}

/// One open WebSocket, with the state the protocol needs.
pub struct WsSession {
    connection: Box<dyn WsConnection>,
    locale: String,
    next_subscription: u64,
    /// Last payload of each subscription, for `D` (delta) frames.
    previous: BTreeMap<String, String>,
}

impl WsSession {
    pub fn new(connection: Box<dyn WsConnection>, locale: &str) -> Self {
        Self {
            connection,
            locale: locale.to_owned(),
            next_subscription: 0,
            previous: BTreeMap::new(),
        }
    }

    /// Opens the connection: `wss://` only, cookie-authenticated (the SDK
    /// refuses anything else).
    pub async fn open(cookies: &str, locale: &str) -> Result<Self> {
        let url = url(protocol::WS_URL)?;
        let request = WsRequest::new(url)
            .header("cookie", cookies)
            .header("origin", protocol::WS_ORIGIN);
        let client = WsClient::from_backend(std::sync::Arc::new(crate::ws_live::LiveWsBackend));
        let connection = client.connect(request).await?;
        let mut session = Self::new(connection, locale);
        session.handshake().await?;
        Ok(session)
    }

    async fn handshake(&mut self) -> Result<()> {
        let message = json!({
            "locale": self.locale,
            "platformId": "webtrading",
            "platformVersion": "chrome - 94.0.4606",
            "clientId": "app.traderepublic.com",
            "clientVersion": "5582",
        });
        self.send_text(&format!("connect {WS_CONNECT_ID} {message}"))
            .await?;
        let reply = self.receive(Duration::from_secs(10)).await?;
        match reply {
            Some(WsMessage::Text(text)) if text == "connected" => Ok(()),
            Some(other) => Err(Error::Ws(format!("unexpected handshake reply ({other:?})"))),
            None => Err(Error::Ws(
                "connection closed during the handshake".to_owned(),
            )),
        }
    }

    async fn send_text(&mut self, text: &str) -> Result<()> {
        self.connection
            .send(WsMessage::text(text))
            .await
            .map_err(Error::Connector)
    }

    async fn receive(&mut self, timeout: Duration) -> Result<Option<WsMessage>> {
        match tokio::time::timeout(timeout, self.connection.recv()).await {
            Ok(received) => Ok(received?),
            Err(_) => Err(Error::Ws(format!("nothing received within {timeout:?}"))),
        }
    }

    pub async fn subscribe(&mut self, topic: Value) -> Result<String> {
        self.next_subscription += 1;
        let id = self.next_subscription.to_string();
        self.send_text(&format!("sub {id} {topic}")).await?;
        Ok(id)
    }

    pub async fn unsubscribe(&mut self, id: &str) -> Result<()> {
        self.previous.remove(id);
        self.send_text(&format!("unsub {id}")).await
    }

    /// The next frame. `None` once the connection is closed.
    pub async fn next_event(&mut self, timeout: Duration) -> Result<Option<Event>> {
        let message = self.receive(timeout).await?;
        self.decode(message)
    }

    /// Like [`WsSession::next_event`], but a quiet subscription is not an error:
    /// a ticker sends nothing until the next trade.
    pub async fn try_next_event(&mut self, timeout: Duration) -> Result<Option<Event>> {
        match tokio::time::timeout(timeout, self.connection.recv()).await {
            Ok(received) => self.decode(received?),
            Err(_) => Ok(None),
        }
    }

    fn decode(&mut self, message: Option<WsMessage>) -> Result<Option<Event>> {
        let Some(message) = message else {
            return Ok(None);
        };
        let WsMessage::Text(text) = message else {
            return Ok(None);
        };
        let Some(frame) = protocol::parse_frame(&text) else {
            return Ok(None);
        };
        match frame.code {
            FrameCode::Answer => {
                self.previous
                    .insert(frame.subscription.clone(), frame.payload.clone());
                Ok(Some(Event::Data {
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
                Ok(Some(Event::Data {
                    subscription: frame.subscription,
                    value: parse_json(&merged)?,
                }))
            }
            FrameCode::Complete => Ok(Some(Event::Complete {
                subscription: frame.subscription,
            })),
            FrameCode::Error => Ok(Some(Event::Failed {
                subscription: frame.subscription,
                detail: truncate(&frame.payload),
            })),
        }
    }

    /// Waits for the answer to `id`. Frames of other subscriptions are ignored:
    /// a `C` or `E` they receive is not this subscription's business.
    pub async fn answer(&mut self, id: &str, timeout: Duration) -> Result<Value> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return Err(Error::Protocol(format!(
                    "no answer on subscription {id} within {timeout:?}"
                )));
            }
            match self.next_event(remaining).await? {
                None => {
                    return Err(Error::Protocol(format!(
                        "the connection closed before subscription {id} answered"
                    )));
                }
                Some(Event::Data {
                    subscription,
                    value,
                }) if subscription == id => return Ok(value),
                Some(Event::Complete { subscription }) if subscription == id => {
                    return Err(Error::Protocol(format!(
                        "the server closed subscription {id} before its answer"
                    )));
                }
                Some(Event::Failed {
                    subscription,
                    detail,
                }) if subscription == id => {
                    return Err(Error::Protocol(format!(
                        "subscription {id} failed: {detail}"
                    )));
                }
                Some(_) => {}
            }
        }
    }

    pub async fn close(&mut self) -> Result<()> {
        self.connection.close().await.map_err(Error::Connector)
    }
}

fn parse_json(payload: &str) -> Result<Value> {
    if payload.trim().is_empty() {
        return Ok(Value::Null);
    }
    Ok(serde_json::from_str(payload)?)
}

/// A short, data-free rendering of a failed payload for the error message.
/// Long enough to read a full `errorMessage`, which is where Trade Republic
/// names the topic it did not accept.
fn truncate(payload: &str) -> String {
    const LIMIT: usize = 400;
    let cleaned: String = payload
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(LIMIT)
        .collect();
    cleaned
}

/// Parses an absolute URL, with an error that never echoes the input.
pub fn url(raw: &str) -> Result<solde_connector_sdk::http::Url> {
    solde_connector_sdk::http::Url::parse(raw)
        .map_err(|_| Error::Protocol("invalid URL".to_owned()))
}
