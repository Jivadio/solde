// SPDX-License-Identifier: AGPL-3.0-or-later
//! [`WsClient`]: the mandatory WebSocket client (first user: Trade Republic).
//!
//! Like [`HttpClient`](crate::http::HttpClient), it is the only way a
//! connector may open a WebSocket:
//!
//! - `wss://` only (`ws://` is refused);
//! - logs host and a redacted path only, never the query, the headers or a
//!   frame (frames carry tokens and account data);
//! - [`WsMessage`]'s `Debug` shows the kind and the length, never the payload;
//! - tests run offline against a scripted [`WsBackend`]
//!   (`testkit::ScriptedWs`).
//!
//! This module holds the contract and the injection point. The live backend
//! (tokio-tungstenite) is a separate change, see the PR description.

use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;

use crate::connector::ConnectorError;
use crate::http::{Url, redact_path};

/// Largest frame accepted (1 MiB). Backends must refuse bigger ones.
pub const MAX_FRAME_BYTES: usize = 1024 * 1024;

/// One data frame. Control frames (ping, pong, close) are handled by the
/// backend and never reach the connector.
#[derive(Clone, PartialEq, Eq)]
pub enum WsMessage {
    Text(String),
    Binary(Vec<u8>),
}

impl WsMessage {
    pub fn text(s: impl Into<String>) -> Self {
        Self::Text(s.into())
    }

    /// Payload length in bytes.
    pub fn len(&self) -> usize {
        match self {
            Self::Text(s) => s.len(),
            Self::Binary(b) => b.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl fmt::Debug for WsMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = match self {
            Self::Text(_) => "Text",
            Self::Binary(_) => "Binary",
        };
        write!(f, "WsMessage::{kind}({} bytes)", self.len())
    }
}

/// A connection request: URL plus extra headers (e.g. `Origin`).
/// `Debug` shows neither the query nor the header values.
pub struct WsRequest {
    url: Url,
    headers: Vec<(String, String)>,
}

impl WsRequest {
    pub fn new(url: Url) -> Self {
        Self {
            url,
            headers: Vec::new(),
        }
    }

    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_owned(), value.to_owned()));
        self
    }

    pub fn url(&self) -> &Url {
        &self.url
    }

    pub fn headers(&self) -> &[(String, String)] {
        &self.headers
    }
}

impl fmt::Debug for WsRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WsRequest")
            .field("host", &self.url.host_str().unwrap_or_default())
            .field("path", &redact_path(self.url.path()))
            .field("headers", &self.headers.len())
            .finish()
    }
}

/// An open connection, owned by one task.
#[async_trait]
pub trait WsConnection: Send {
    async fn send(&mut self, message: WsMessage) -> Result<(), ConnectorError>;

    /// The next data frame, or `None` once the server closed the connection
    /// cleanly.
    async fn recv(&mut self) -> Result<Option<WsMessage>, ConnectorError>;

    /// Sends a close frame. Safe to call twice.
    async fn close(&mut self) -> Result<(), ConnectorError>;
}

/// Where connections come from: the live backend in production, a scripted
/// one in tests (`testkit::ScriptedWs`).
#[async_trait]
pub trait WsBackend: Send + Sync {
    async fn connect(&self, request: WsRequest) -> Result<Box<dyn WsConnection>, ConnectorError>;
}

/// Client handed to connectors through `ConnectorEnv`. Cheap to clone.
#[derive(Clone)]
pub struct WsClient {
    backend: Arc<dyn WsBackend>,
}

impl WsClient {
    /// Any [`WsBackend`], e.g. a scripted one in tests.
    pub fn from_backend(backend: Arc<dyn WsBackend>) -> Self {
        Self { backend }
    }

    /// Opens a connection. Refuses anything but `wss://`.
    pub async fn connect(
        &self,
        request: WsRequest,
    ) -> Result<Box<dyn WsConnection>, ConnectorError> {
        if request.url.scheme() != "wss" {
            return Err(ConnectorError::broken("refusing a non-WSS URL"));
        }
        let host = request.url.host_str().unwrap_or_default();
        let shown = redact_path(request.url.path());
        tracing::debug!(host = %host, path = %shown, "ws connect");
        self.backend.connect(request).await
    }
}

impl fmt::Debug for WsClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("WsClient")
    }
}
