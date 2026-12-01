// SPDX-License-Identifier: AGPL-3.0-or-later
//! One error type for the probe: everything the CLI can fail with, so `?` is
//! enough everywhere and no `unwrap` is needed.

use std::fmt;

use solde_connector_sdk::ConnectorError;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug)]
pub enum Error {
    /// The SDK refused or failed a request (see `ConnectorError`).
    Connector(ConnectorError),
    Io(std::io::Error),
    Json(serde_json::Error),
    /// A usage mistake: a missing environment variable, an unknown command.
    Usage(String),
    /// The bank answered something the probe cannot read. Never holds account
    /// data: only shapes, statuses and field names.
    Protocol(String),
    /// The probe refused to go on on purpose (a safety stop, a host outside
    /// the allow-list). Not a bank failure.
    Stopped(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Connector(err) => write!(f, "{err}"),
            Self::Io(err) => write!(f, "i/o error: {err}"),
            Self::Json(err) => write!(f, "invalid JSON: {err}"),
            Self::Usage(msg) => write!(f, "{msg}"),
            Self::Protocol(msg) => write!(f, "protocol error: {msg}"),
            Self::Stopped(msg) => write!(f, "stopped: {msg}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<ConnectorError> for Error {
    fn from(err: ConnectorError) -> Self {
        Self::Connector(err)
    }
}

impl From<std::io::Error> for Error {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err)
    }
}

impl From<serde_json::Error> for Error {
    fn from(err: serde_json::Error) -> Self {
        Self::Json(err)
    }
}
