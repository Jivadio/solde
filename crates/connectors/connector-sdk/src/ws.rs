// SPDX-License-Identifier: AGPL-3.0-or-later
//! [`WsClient`]: the mandatory WebSocket client (first user: Trade Republic).
//!
//! Like [`HttpClient`](crate::http::HttpClient), it is the only way a
//! connector may open a WebSocket:
//!
//! - `wss://` only (`ws://` is refused, unless explicitly allowed for local
//!   test servers with [`WsConfig::with_plain_ws`]);
//! - logs host and a redacted path only, never the query, the headers or a
//!   frame (frames carry tokens and account data);
//! - [`WsMessage`]'s `Debug` shows the kind and the length, never the payload;
//! - frames are capped at [`MAX_FRAME_BYTES`]; connecting and each `send` or
//!   `recv` time out after [`WsConfig::timeout`];
//! - three modes ([`WsMode`]), like the HTTP client:
//!   - `Live`: real network (tokio-tungstenite, rustls with the ring provider
//!     and the Mozilla roots, the same TLS setup as the HTTP client);
//!   - `Replay`: answers from a [`WsFixtureSet`], fully offline;
//!   - `Record`: real network, and every connection is written to a fixture
//!     directory after going through a [`Scrubber`]. Frames the connector
//!     sends and request headers are never recorded.
//! - tests can also script a connection step by step
//!   (`testkit::ScriptedWs`).
//!
//! Redirects are not followed: a handshake answered with anything but `101`
//! is an error (`429` becomes [`ConnectorError::RateLimited`]).
//!
//! # Fixture format
//!
//! One JSON file per connection, loaded in file-name order:
//!
//! ```json
//! {
//!   "request": { "path": "/", "query": "lang=fr" },
//!   "frames": [
//!     { "text": "connected" },
//!     { "text": "1 A {\"accounts\":[]}" },
//!     { "text": { "type": "ping" } },
//!     { "binary": "raw UTF-8 bytes" }
//!   ]
//! }
//! ```
//!
//! A connection matches on path and query (exact; the host is ignored).
//! When several files match, connections take them in order; opening more
//! connections than there are fixtures is an error (strict). `frames` are the
//! frames the server sent, served by `recv` in order, then `recv` returns
//! `None` (a clean close). Frames the connector sends are accepted and not
//! checked. A `text` that is a JSON string is served as is; any other JSON
//! value is served serialized. `binary` holds UTF-8 text: the recorder
//! refuses binary frames that are not UTF-8, since it cannot scrub them.
//!
//! The recorder scrubs a text frame that is JSON as JSON (sensitive keys
//! included); a text frame made of a prefix and a JSON payload (Trade
//! Republic's `1 A {...}`) gets its payload scrubbed as JSON and its prefix as
//! text; anything else is scrubbed as text.

use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio_tungstenite::tungstenite;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::{Connector, MaybeTlsStream, WebSocketStream};
use zeroize::Zeroizing;

use crate::connector::ConnectorError;
use crate::http::{DEFAULT_TIMEOUT, Url, redact_path, tls_config};
use crate::scrub::Scrubber;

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

/// Where connections come from.
#[non_exhaustive]
// Built once per client; boxing the scrubber would only complicate the API.
#[allow(clippy::large_enum_variant)]
pub enum WsMode {
    Live,
    Replay(WsFixtureSet),
    /// Live, and each connection, scrubbed by `scrubber`, is written to `dir`.
    Record {
        dir: PathBuf,
        scrubber: Scrubber,
    },
}

/// [`WsClient`] settings. Start from [`WsConfig::live`], [`WsConfig::replay`]
/// or [`WsConfig::record`].
#[non_exhaustive]
pub struct WsConfig {
    pub mode: WsMode,
    /// Limit for the handshake and for each `send` or `recv`.
    pub timeout: Duration,
    /// Allow plain `ws://` URLs (local test servers only). Default: false.
    pub allow_plain_ws: bool,
}

impl WsConfig {
    pub fn new(mode: WsMode) -> Self {
        Self {
            mode,
            timeout: DEFAULT_TIMEOUT,
            allow_plain_ws: false,
        }
    }

    pub fn live() -> Self {
        Self::new(WsMode::Live)
    }

    pub fn replay(fixtures: WsFixtureSet) -> Self {
        Self::new(WsMode::Replay(fixtures))
    }

    /// Record mode with the default [`Scrubber`].
    pub fn record(dir: impl Into<PathBuf>) -> Result<Self, ConnectorError> {
        Ok(Self::record_with(dir, Scrubber::new()?))
    }

    /// Record mode with your own scrubber (add bank keys with
    /// [`Scrubber::with_key`]).
    pub fn record_with(dir: impl Into<PathBuf>, scrubber: Scrubber) -> Self {
        Self::new(WsMode::Record {
            dir: dir.into(),
            scrubber,
        })
    }

    /// How long the handshake and each `send` or `recv` may take. A bank
    /// that stays quiet longer than this makes `recv` fail with a timeout.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Allows plain `ws://` (local test servers only).
    pub fn with_plain_ws(mut self) -> Self {
        self.allow_plain_ws = true;
        self
    }
}

/// Client handed to connectors through `ConnectorEnv`. Cheap to clone.
#[derive(Clone)]
pub struct WsClient {
    backend: Arc<dyn WsBackend>,
    allow_plain_ws: bool,
}

impl WsClient {
    pub fn new(config: WsConfig) -> Result<Self, ConnectorError> {
        let backend: Arc<dyn WsBackend> = match config.mode {
            WsMode::Live => Arc::new(LiveWs::new(config.timeout)?),
            WsMode::Replay(set) => Arc::new(ReplayWs {
                set,
                cursor: Mutex::new(BTreeMap::new()),
            }),
            WsMode::Record { dir, scrubber } => Arc::new(RecordWs {
                live: LiveWs::new(config.timeout)?,
                recorder: Arc::new(WsRecorder {
                    dir,
                    scrubber: Mutex::new(scrubber),
                    seq: AtomicUsize::new(0),
                }),
            }),
        };
        Ok(Self {
            backend,
            allow_plain_ws: config.allow_plain_ws,
        })
    }

    /// Shorthand for a replay client.
    pub fn replay(fixtures: WsFixtureSet) -> Result<Self, ConnectorError> {
        Self::new(WsConfig::replay(fixtures))
    }

    /// Any [`WsBackend`], e.g. a scripted one in tests.
    pub fn from_backend(backend: Arc<dyn WsBackend>) -> Self {
        Self {
            backend,
            allow_plain_ws: false,
        }
    }

    /// Opens a connection. Refuses anything but `wss://` (and `ws://` when
    /// the client allows it).
    pub async fn connect(
        &self,
        request: WsRequest,
    ) -> Result<Box<dyn WsConnection>, ConnectorError> {
        let scheme = request.url.scheme();
        if scheme != "wss" && !(scheme == "ws" && self.allow_plain_ws) {
            return Err(ConnectorError::broken("refusing a non-WSS URL"));
        }
        let host = request.url.host_str().unwrap_or_default().to_owned();
        let shown = redact_path(request.url.path());
        tracing::debug!(host = %host, path = %shown, "ws connect");
        let conn = self.backend.connect(request).await?;
        tracing::debug!(host = %host, path = %shown, "ws connected");
        Ok(conn)
    }
}

impl fmt::Debug for WsClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("WsClient")
    }
}

// --- Live -------------------------------------------------------------------

/// tokio-tungstenite over rustls (the SDK's TLS config).
struct LiveWs {
    tls: Arc<rustls::ClientConfig>,
    timeout: Duration,
}

impl LiveWs {
    fn new(timeout: Duration) -> Result<Self, ConnectorError> {
        Ok(Self {
            tls: Arc::new(tls_config()?),
            timeout,
        })
    }
}

/// Maps a tungstenite error to a generic one: never the URL, a header or a
/// frame.
fn ws_error(err: &tungstenite::Error) -> ConnectorError {
    use tungstenite::Error as E;
    match err {
        E::Http(resp) if resp.status().as_u16() == 429 => {
            let retry_after = resp
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.trim().parse::<u64>().ok())
                .map(Duration::from_secs);
            ConnectorError::RateLimited { retry_after }
        }
        E::Http(resp) => ConnectorError::Network(format!(
            "WebSocket handshake refused (status {})",
            resp.status().as_u16()
        )),
        E::Capacity(_) => ConnectorError::broken("WebSocket frame too large"),
        E::Url(_) | E::HttpFormat(_) => ConnectorError::broken("invalid WebSocket request"),
        E::Tls(_) => ConnectorError::Network("TLS failure".to_owned()),
        E::Io(_) => ConnectorError::Network("connection failed".to_owned()),
        E::ConnectionClosed | E::AlreadyClosed => {
            ConnectorError::Network("connection closed".to_owned())
        }
        _ => ConnectorError::Network("WebSocket protocol error".to_owned()),
    }
}

fn timed_out() -> ConnectorError {
    ConnectorError::Network("timeout".to_owned())
}

#[async_trait]
impl WsBackend for LiveWs {
    async fn connect(&self, request: WsRequest) -> Result<Box<dyn WsConnection>, ConnectorError> {
        let WsRequest { url, headers } = request;
        let mut req = url
            .as_str()
            .into_client_request()
            .map_err(|e| ws_error(&e))?;
        for (name, value) in &headers {
            let name = tungstenite::http::HeaderName::from_bytes(name.as_bytes())
                .map_err(|_| ConnectorError::broken("invalid header name"))?;
            let mut value = tungstenite::http::HeaderValue::from_str(value)
                .map_err(|_| ConnectorError::broken("invalid header value"))?;
            value.set_sensitive(true);
            req.headers_mut().append(name, value);
        }
        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX_FRAME_BYTES))
            .max_frame_size(Some(MAX_FRAME_BYTES));
        let connecting = tokio_tungstenite::connect_async_tls_with_config(
            req,
            Some(config),
            true,
            Some(Connector::Rustls(self.tls.clone())),
        );
        let (stream, _response) = tokio::time::timeout(self.timeout, connecting)
            .await
            .map_err(|_| timed_out())?
            .map_err(|e| ws_error(&e))?;
        Ok(Box::new(LiveConnection {
            stream,
            timeout: self.timeout,
            closed: false,
        }))
    }
}

struct LiveConnection {
    stream: WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>,
    timeout: Duration,
    closed: bool,
}

#[async_trait]
impl WsConnection for LiveConnection {
    async fn send(&mut self, message: WsMessage) -> Result<(), ConnectorError> {
        if self.closed {
            return Err(ConnectorError::Network("connection closed".to_owned()));
        }
        let frame = match message {
            WsMessage::Text(t) => tungstenite::Message::text(t),
            WsMessage::Binary(b) => tungstenite::Message::binary(b),
        };
        tokio::time::timeout(self.timeout, self.stream.send(frame))
            .await
            .map_err(|_| timed_out())?
            .map_err(|e| ws_error(&e))
    }

    async fn recv(&mut self) -> Result<Option<WsMessage>, ConnectorError> {
        use tungstenite::Message as M;
        while !self.closed {
            let next = tokio::time::timeout(self.timeout, self.stream.next())
                .await
                .map_err(|_| timed_out())?;
            match next {
                Some(Ok(M::Text(t))) => return Ok(Some(WsMessage::Text(t.as_str().to_owned()))),
                Some(Ok(M::Binary(b))) => return Ok(Some(WsMessage::Binary(b.to_vec()))),
                // tungstenite answers pings itself.
                Some(Ok(M::Ping(_) | M::Pong(_) | M::Frame(_))) => {}
                Some(Ok(M::Close(_))) => {
                    self.closed = true;
                    // Best effort: sends tungstenite's queued close reply.
                    let _ = tokio::time::timeout(self.timeout, self.stream.flush()).await;
                }
                None
                | Some(Err(
                    tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed,
                )) => self.closed = true,
                Some(Err(e)) => return Err(ws_error(&e)),
            }
        }
        Ok(None)
    }

    async fn close(&mut self) -> Result<(), ConnectorError> {
        if self.closed {
            return Ok(());
        }
        self.closed = true;
        match tokio::time::timeout(self.timeout, self.stream.close(None)).await {
            Ok(
                Ok(())
                | Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed),
            ) => Ok(()),
            Ok(Err(e)) => Err(ws_error(&e)),
            Err(_) => Err(timed_out()),
        }
    }
}

// --- Fixtures and replay ----------------------------------------------------

#[derive(Serialize, Deserialize)]
struct WsFixtureFile {
    request: WsFixtureRequest,
    #[serde(default)]
    frames: Vec<WsFixtureFrame>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
struct WsFixtureRequest {
    path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    query: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum WsFixtureFrame {
    Text(Value),
    Binary(String),
}

/// Fixtures loaded for [`WsMode::Replay`]: one recorded connection per file.
#[derive(Debug, Clone, Default)]
pub struct WsFixtureSet {
    entries: BTreeMap<WsFixtureRequest, Vec<Vec<WsMessage>>>,
}

impl WsFixtureSet {
    /// Loads every `*.json` file of `dir` (not recursive), in file-name order.
    pub fn from_dir(dir: impl AsRef<Path>) -> Result<Self, ConnectorError> {
        let mut files: Vec<(String, String)> = Vec::new();
        let entries = std::fs::read_dir(dir.as_ref())
            .map_err(|_| ConnectorError::broken("cannot read the fixture directory"))?;
        for entry in entries {
            let path = entry
                .map_err(|_| ConnectorError::broken("cannot read the fixture directory"))?
                .path();
            if path.extension().is_some_and(|e| e == "json") {
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
                let text = std::fs::read_to_string(&path)
                    .map_err(|_| ConnectorError::broken("cannot read a fixture file"))?;
                files.push((name.unwrap_or_default(), text));
            }
        }
        files.sort();
        Self::parse(files.iter().map(|(n, t)| (n.as_str(), t.as_str())))
    }

    /// Builds a set from `(file name, JSON)` pairs, e.g. `include_str!`ed
    /// fixtures. Pairs are sorted by name.
    pub fn from_static(files: &[(&str, &str)]) -> Result<Self, ConnectorError> {
        let mut files = files.to_vec();
        files.sort();
        Self::parse(files.into_iter())
    }

    fn parse<'a>(files: impl Iterator<Item = (&'a str, &'a str)>) -> Result<Self, ConnectorError> {
        let mut set = Self::default();
        for (name, text) in files {
            let file: WsFixtureFile = serde_json::from_str(text)
                .map_err(|e| ConnectorError::broken(format!("invalid fixture {name}: {e}")))?;
            let mut frames = Vec::with_capacity(file.frames.len());
            for frame in file.frames {
                frames.push(match frame {
                    WsFixtureFrame::Text(Value::String(s)) => WsMessage::Text(s),
                    WsFixtureFrame::Text(v) => WsMessage::Text(v.to_string()),
                    WsFixtureFrame::Binary(s) => WsMessage::Binary(s.into_bytes()),
                });
            }
            let key = WsFixtureRequest {
                path: file.request.path,
                query: file.request.query.filter(|q| !q.is_empty()),
            };
            set.entries.entry(key).or_default().push(frames);
        }
        Ok(set)
    }

    /// Number of distinct URLs this set can answer.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

struct ReplayWs {
    set: WsFixtureSet,
    cursor: Mutex<BTreeMap<WsFixtureRequest, usize>>,
}

#[async_trait]
impl WsBackend for ReplayWs {
    async fn connect(&self, request: WsRequest) -> Result<Box<dyn WsConnection>, ConnectorError> {
        let key = WsFixtureRequest {
            path: request.url.path().to_owned(),
            query: request
                .url
                .query()
                .filter(|q| !q.is_empty())
                .map(str::to_owned),
        };
        let shown = redact_path(&key.path);
        let Some(connections) = self.set.entries.get(&key) else {
            return Err(ConnectorError::Network(format!(
                "replay: no WebSocket fixture for {shown}"
            )));
        };
        let mut cursor = self
            .cursor
            .lock()
            .map_err(|_| ConnectorError::broken("replay state poisoned"))?;
        let index = cursor.entry(key.clone()).or_insert(0);
        let Some(frames) = connections.get(*index) else {
            return Err(ConnectorError::Network(format!(
                "replay: WebSocket fixtures exhausted for {shown} (connection {})",
                *index + 1
            )));
        };
        *index += 1;
        Ok(Box::new(ReplayConnection {
            frames: frames.iter().cloned().collect(),
            closed: false,
        }))
    }
}

struct ReplayConnection {
    frames: VecDeque<WsMessage>,
    closed: bool,
}

#[async_trait]
impl WsConnection for ReplayConnection {
    async fn send(&mut self, _message: WsMessage) -> Result<(), ConnectorError> {
        if self.closed {
            return Err(ConnectorError::Network("connection closed".to_owned()));
        }
        Ok(())
    }

    async fn recv(&mut self) -> Result<Option<WsMessage>, ConnectorError> {
        if self.closed {
            return Ok(None);
        }
        Ok(self.frames.pop_front())
    }

    async fn close(&mut self) -> Result<(), ConnectorError> {
        self.closed = true;
        Ok(())
    }
}

// --- Record -----------------------------------------------------------------

struct RecordWs {
    live: LiveWs,
    recorder: Arc<WsRecorder>,
}

struct WsRecorder {
    dir: PathBuf,
    scrubber: Mutex<Scrubber>,
    seq: AtomicUsize,
}

#[async_trait]
impl WsBackend for RecordWs {
    async fn connect(&self, request: WsRequest) -> Result<Box<dyn WsConnection>, ConnectorError> {
        let url = request.url.clone();
        let inner = self.live.connect(request).await?;
        let (path, query) = {
            let mut scrubber = self
                .recorder
                .scrubber
                .lock()
                .map_err(|_| ConnectorError::broken("recorder state poisoned"))?;
            let path = scrubber.scrub_path(url.path());
            let query = url
                .query()
                .filter(|q| !q.is_empty())
                .map(|q| scrubber.scrub_query(q));
            (path, query)
        };
        let seq = self.recorder.seq.fetch_add(1, Ordering::SeqCst);
        let slug: String = path
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() {
                    c.to_ascii_lowercase()
                } else {
                    '-'
                }
            })
            .collect::<String>()
            .trim_matches('-')
            .chars()
            .take(60)
            .collect();
        let name = if slug.is_empty() {
            format!("{seq:04}-ws.json")
        } else {
            format!("{seq:04}-ws-{slug}.json")
        };
        let conn = RecordConnection {
            inner,
            recorder: self.recorder.clone(),
            file: WsFixtureFile {
                request: WsFixtureRequest { path, query },
                frames: Vec::new(),
            },
            path: self.recorder.dir.join(name),
        };
        conn.write()?;
        Ok(Box::new(conn))
    }
}

struct RecordConnection {
    inner: Box<dyn WsConnection>,
    recorder: Arc<WsRecorder>,
    file: WsFixtureFile,
    path: PathBuf,
}

impl RecordConnection {
    /// Rewrites the whole fixture, so a recording cut short is still usable.
    fn write(&self) -> Result<(), ConnectorError> {
        let json = serde_json::to_string_pretty(&self.file)
            .map_err(|_| ConnectorError::broken("cannot encode a fixture"))?;
        std::fs::create_dir_all(&self.recorder.dir)
            .and_then(|()| std::fs::write(&self.path, json + "\n"))
            .map_err(|_| ConnectorError::broken("cannot write a fixture"))
    }

    fn scrub(&self, message: &WsMessage) -> Result<WsFixtureFrame, ConnectorError> {
        let mut scrubber = self
            .recorder
            .scrubber
            .lock()
            .map_err(|_| ConnectorError::broken("recorder state poisoned"))?;
        Ok(match message {
            WsMessage::Text(text) => WsFixtureFrame::Text(scrub_frame(&mut scrubber, text)),
            WsMessage::Binary(bytes) => {
                let text = std::str::from_utf8(bytes).map_err(|_| {
                    ConnectorError::broken("cannot record a binary frame that is not UTF-8")
                })?;
                WsFixtureFrame::Binary(scrub_text_frame(&mut scrubber, text))
            }
        })
    }
}

/// A text frame: JSON as JSON, `prefix {json}` as both, else text.
fn scrub_frame(scrubber: &mut Scrubber, text: &str) -> Value {
    if let Ok(mut json) = serde_json::from_str::<Value>(text)
        && (json.is_object() || json.is_array())
    {
        scrubber.scrub_json(&mut json);
        return json;
    }
    Value::String(scrub_text_frame(scrubber, text))
}

fn scrub_text_frame(scrubber: &mut Scrubber, text: &str) -> String {
    if let Some(start) = text.find(['{', '['])
        && let Ok(mut json) = serde_json::from_str::<Value>(&text[start..])
    {
        scrubber.scrub_json(&mut json);
        let prefix = Zeroizing::new(text[..start].to_owned());
        return format!("{}{json}", scrubber.scrub_text(&prefix));
    }
    scrubber.scrub_text(text)
}

#[async_trait]
impl WsConnection for RecordConnection {
    async fn send(&mut self, message: WsMessage) -> Result<(), ConnectorError> {
        self.inner.send(message).await
    }

    async fn recv(&mut self) -> Result<Option<WsMessage>, ConnectorError> {
        let message = self.inner.recv().await?;
        if let Some(m) = &message {
            let frame = self.scrub(m)?;
            self.file.frames.push(frame);
            self.write()?;
        }
        Ok(message)
    }

    async fn close(&mut self) -> Result<(), ConnectorError> {
        self.inner.close().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scrubbed(text: &str) -> String {
        let mut scrubber = Scrubber::new().unwrap();
        match scrub_frame(&mut scrubber, text) {
            Value::String(s) => s,
            v => v.to_string(),
        }
    }

    #[test]
    fn scrubs_json_prefixed_and_plain_frames() {
        assert_eq!(
            scrubbed(r#"{"token":"abc","n":1}"#),
            r#"{"n":1,"token":"SCRUBBED"}"#
        );
        assert_eq!(
            scrubbed(r#"1 A {"iban":"FR00TEST000000000000000001A"}"#),
            r#"1 A {"iban":"FR7600000000000000000000001"}"#
        );
        assert_eq!(scrubbed("connected"), "connected");
        assert_eq!(scrubbed("echo"), "echo");
    }

    #[tokio::test]
    async fn replay_matches_url_in_order_and_is_strict() {
        let set = WsFixtureSet::from_static(&[
            (
                "2.json",
                r#"{"request":{"path":"/"},"frames":[{"text":"second"}]}"#,
            ),
            (
                "1.json",
                r#"{"request":{"path":"/"},"frames":[{"text":"first"},{"text":{"a":1}},{"binary":"b"}]}"#,
            ),
            (
                "3.json",
                r#"{"request":{"path":"/q","query":"x=1"}}"#,
            ),
        ])
        .unwrap();
        assert_eq!(set.len(), 2);
        let client = WsClient::replay(set).unwrap();
        let url = |s: &str| Url::parse(&format!("wss://any.invalid{s}")).unwrap();
        {
            let mut c = client.connect(WsRequest::new(url("/"))).await.unwrap();
            c.send(WsMessage::text("ignored")).await.unwrap();
            assert_eq!(c.recv().await.unwrap(), Some(WsMessage::text("first")));
            assert_eq!(c.recv().await.unwrap(), Some(WsMessage::text(r#"{"a":1}"#)));
            assert_eq!(
                c.recv().await.unwrap(),
                Some(WsMessage::Binary(b"b".to_vec()))
            );
            assert_eq!(c.recv().await.unwrap(), None);
            c.close().await.unwrap();
            assert!(c.send(WsMessage::text("late")).await.is_err());
            let mut c = client.connect(WsRequest::new(url("/"))).await.unwrap();
            assert_eq!(c.recv().await.unwrap(), Some(WsMessage::text("second")));
            let exhausted = client.connect(WsRequest::new(url("/"))).await.err();
            assert!(
                matches!(&exhausted, Some(ConnectorError::Network(m)) if m.contains("exhausted"))
            );
            let mut c = client.connect(WsRequest::new(url("/q?x=1"))).await.unwrap();
            assert_eq!(c.recv().await.unwrap(), None);
            let missing = client
                .connect(WsRequest::new(url("/accounts/12345678901")))
                .await
                .err();
            assert_eq!(
                missing,
                Some(ConnectorError::Network(
                    "replay: no WebSocket fixture for /accounts/{id}".to_owned()
                ))
            );
        }
    }

    #[tokio::test]
    async fn live_refuses_plain_ws() {
        let client = WsClient::new(WsConfig::live()).unwrap();
        let url = Url::parse("ws://127.0.0.1:9/").unwrap();
        let err = client.connect(WsRequest::new(url)).await.err();
        assert!(matches!(err, Some(ConnectorError::Broken { .. })));
    }
}
