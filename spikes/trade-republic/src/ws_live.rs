// SPDX-License-Identifier: AGPL-3.0-or-later
//! The live [`WsBackend`] the SDK does not ship yet (the contract landed in
//! `crates/connectors/connector-sdk/src/ws.rs`, the backend did not).
//!
//! The probe needs it to answer the "quotes over a WebSocket" question, and it
//! is a candidate to move into the SDK once the spike confirms the protocol.
//! It keeps the SDK's rules: `wss://` only (checked by [`WsClient`]), frames
//! capped at [`MAX_FRAME_BYTES`], and no frame ever logged.

use futures_util::{SinkExt as _, StreamExt as _};
use solde_connector_sdk::ConnectorError;
use solde_connector_sdk::async_trait;
use solde_connector_sdk::ws::{MAX_FRAME_BYTES, WsBackend, WsConnection, WsMessage, WsRequest};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::{HeaderName, HeaderValue};
use tokio_tungstenite::tungstenite::{Error as TungsteniteError, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

/// Opens real WebSocket connections with `tokio-tungstenite`.
pub struct LiveWsBackend;

#[async_trait]
impl WsBackend for LiveWsBackend {
    async fn connect(&self, request: WsRequest) -> Result<Box<dyn WsConnection>, ConnectorError> {
        let mut client_request = request
            .url()
            .as_str()
            .into_client_request()
            .map_err(|_| ConnectorError::broken("cannot build the WebSocket request"))?;
        for (name, value) in request.headers() {
            let name = HeaderName::from_bytes(name.as_bytes())
                .map_err(|_| ConnectorError::broken("invalid WebSocket header name"))?;
            let value = HeaderValue::from_str(value)
                .map_err(|_| ConnectorError::broken("invalid WebSocket header value"))?;
            client_request.headers_mut().insert(name, value);
        }
        let (stream, _response) = tokio_tungstenite::connect_async(client_request)
            .await
            .map_err(map_error)?;
        Ok(Box::new(LiveWsConnection { stream }))
    }
}

struct LiveWsConnection {
    stream: WebSocketStream<MaybeTlsStream<TcpStream>>,
}

#[async_trait]
impl WsConnection for LiveWsConnection {
    async fn send(&mut self, message: WsMessage) -> Result<(), ConnectorError> {
        let message = match message {
            WsMessage::Text(text) => Message::text(text),
            WsMessage::Binary(bytes) => Message::binary(bytes),
        };
        self.stream.send(message).await.map_err(map_error)
    }

    async fn recv(&mut self) -> Result<Option<WsMessage>, ConnectorError> {
        loop {
            let Some(message) = self.stream.next().await else {
                return Ok(None);
            };
            match message.map_err(map_error)? {
                Message::Text(text) => {
                    let text = text.as_str().to_owned();
                    if text.len() > MAX_FRAME_BYTES {
                        return Err(ConnectorError::broken("WebSocket frame too large"));
                    }
                    return Ok(Some(WsMessage::Text(text)));
                }
                Message::Binary(bytes) => {
                    if bytes.len() > MAX_FRAME_BYTES {
                        return Err(ConnectorError::broken("WebSocket frame too large"));
                    }
                    return Ok(Some(WsMessage::Binary(bytes.to_vec())));
                }
                Message::Close(_) => return Ok(None),
                // Ping, pong and raw frames are the backend's business.
                Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => continue,
            }
        }
    }

    async fn close(&mut self) -> Result<(), ConnectorError> {
        self.stream.close(None).await.map_err(map_error)
    }
}

/// Transport failures are reported without their URL or frame content, but with
/// enough detail to tell a TLS problem from a refused handshake.
fn map_error(err: TungsteniteError) -> ConnectorError {
    let what = match err {
        TungsteniteError::Url(inner) => format!("unsupported URL ({inner})"),
        TungsteniteError::Http(response) => {
            format!(
                "handshake refused with status {}",
                response.status().as_u16()
            )
        }
        TungsteniteError::Io(inner) => format!("i/o error ({:?})", inner.kind()),
        TungsteniteError::Tls(inner) => format!("TLS error ({inner})"),
        TungsteniteError::Protocol(inner) => format!("protocol error ({inner})"),
        TungsteniteError::ConnectionClosed | TungsteniteError::AlreadyClosed => {
            "the connection is closed".to_owned()
        }
        _ => "websocket failed".to_owned(),
    };
    ConnectorError::Network(what)
}
