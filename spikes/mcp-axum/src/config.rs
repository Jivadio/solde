// SPDX-License-Identifier: AGPL-3.0-or-later
//! Spike configuration: transport, bind address, bearer token and allowed
//! origins.
//!
//! Everything here is test-only: the token is obviously fake, the bind address
//! must be loopback and the allowlist is a comma-separated list of origins.

use std::fmt;
use std::net::SocketAddr;

use zeroize::Zeroize;

/// The dummy token used in the README and the tests. Never put a real
/// credential in this spike.
#[cfg(test)]
pub const EXAMPLE_TOKEN: &str = "spike-not-a-real-token";

/// Environment variable holding the bearer token required by the HTTP transport.
pub const TOKEN_VAR: &str = "SPIKE_MCP_TOKEN";
/// Environment variable holding the bind address: a numeric loopback `IP:port`.
pub const BIND_VAR: &str = "SPIKE_MCP_BIND";
/// Environment variable holding the comma-separated allowed `Origin` list.
pub const ORIGINS_VAR: &str = "SPIKE_MCP_ALLOWED_ORIGINS";

/// Default bind address: loopback, unusual port, no privileged access needed.
pub const DEFAULT_BIND: &str = "127.0.0.1:8765";
/// Default allowlist: local development UIs on any port.
pub const DEFAULT_ALLOWED_ORIGINS: &str = "http://localhost:*,http://127.0.0.1:*";

/// How the spike is started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    /// Local client over stdin/stdout: what an editor or a CLI launches.
    Stdio,
    /// Remote client over Streamable HTTP: what a hosted client connects to.
    Http,
}

impl Transport {
    /// Reads the transport from the process arguments (the mode only).
    ///
    /// A known mode with extra arguments is reported as such: answering
    /// `unknown transport "http"` for `http --verbose` sends the reader looking
    /// at the wrong thing.
    pub fn from_args(args: &[String]) -> Result<Self, ConfigError> {
        match args {
            [mode] if mode == "stdio" => Ok(Self::Stdio),
            [mode] if mode == "http" => Ok(Self::Http),
            [mode, extra @ ..] if mode == "stdio" || mode == "http" => {
                Err(ConfigError::UnexpectedArguments {
                    mode: mode.clone(),
                    extra: extra.join(" "),
                })
            }
            [mode, ..] => Err(ConfigError::UnknownTransport(mode.clone())),
            [] => Err(ConfigError::MissingTransport),
        }
    }
}

/// Everything that can go wrong while reading the spike configuration.
///
/// Messages never echo a token: only the shape of the error leaves this module.
#[derive(Debug, PartialEq, Eq)]
pub enum ConfigError {
    MissingTransport,
    UnknownTransport(String),
    UnexpectedArguments { mode: String, extra: String },
    MissingToken,
    EmptyToken,
    InvalidBind(String),
    NonLoopbackBind(SocketAddr),
    InvalidOrigin(String),
    NoAllowedOrigins,
}

impl fmt::Display for ConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingTransport => write!(formatter, "missing transport: use `stdio` or `http`"),
            Self::UnknownTransport(mode) => {
                write!(
                    formatter,
                    "unknown transport {mode:?}: use `stdio` or `http`"
                )
            }
            Self::UnexpectedArguments { mode, extra } => {
                write!(formatter, "`{mode}` takes no argument here, got {extra:?}")
            }
            Self::MissingToken => {
                write!(
                    formatter,
                    "missing {TOKEN_VAR}: the HTTP transport needs a bearer token"
                )
            }
            Self::EmptyToken => write!(formatter, "{TOKEN_VAR} is empty"),
            Self::InvalidBind(value) => write!(
                formatter,
                "{BIND_VAR}={value:?} is not a numeric `IP:port` address, e.g. 127.0.0.1:8765"
            ),
            Self::NonLoopbackBind(addr) => write!(
                formatter,
                "{BIND_VAR}={addr} is not loopback: this spike never listens on a public interface"
            ),
            Self::InvalidOrigin(value) => write!(
                formatter,
                "{ORIGINS_VAR} entry {value:?} is not a `scheme://host[:port|:*]` origin"
            ),
            Self::NoAllowedOrigins => {
                write!(
                    formatter,
                    "{ORIGINS_VAR} does not contain any allowed origin"
                )
            }
        }
    }
}

impl std::error::Error for ConfigError {}

/// The bearer token expected on every Streamable HTTP request.
///
/// Deliberately not `Debug`, `Display`, `Clone` or `Serialize`, and zeroized on
/// drop: a secret must not leak through a log line, a panic payload or a copy.
pub struct BearerToken {
    secret: Vec<u8>,
}

impl BearerToken {
    /// Accepts a non-empty token, ignoring surrounding whitespace.
    pub fn new(secret: &str) -> Result<Self, ConfigError> {
        let secret = secret.trim();
        if secret.is_empty() {
            return Err(ConfigError::EmptyToken);
        }
        Ok(Self {
            secret: secret.as_bytes().to_vec(),
        })
    }

    /// Compares in constant time so a wrong token does not leak its prefix.
    pub fn matches(&self, presented: &[u8]) -> bool {
        constant_time_eq(&self.secret, presented)
    }
}

impl Drop for BearerToken {
    fn drop(&mut self) {
        self.secret.zeroize();
    }
}

/// How the port of an allowed origin is matched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PortRule {
    /// `:*`: any port.
    Any,
    /// An explicit port.
    Exact(u16),
}

/// One entry of the `Origin` allowlist, already parsed and lowercased.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AllowedOrigin {
    scheme: String,
    host: String,
    port: PortRule,
}

impl AllowedOrigin {
    /// Parses `scheme://host`, `scheme://host:port` or `scheme://host:*`.
    ///
    /// An entry without a port matches any port, which is what a local
    /// development server needs while `http://localhost:5173` stays exact.
    pub fn parse(entry: &str) -> Result<Self, ConfigError> {
        let parts =
            split_origin(entry).ok_or_else(|| ConfigError::InvalidOrigin(entry.to_owned()))?;
        Ok(Self {
            scheme: parts.scheme,
            host: parts.host,
            port: parts.port.unwrap_or(PortRule::Any),
        })
    }

    /// Whether a browser `Origin` header value is allowed by this entry.
    pub(crate) fn permits(&self, origin: &OriginHeader) -> bool {
        self.scheme == origin.scheme
            && self.host == origin.host
            && match self.port {
                PortRule::Any => true,
                PortRule::Exact(port) => port == origin.port,
            }
    }

    /// The `scheme://host:port` form, for logging.
    pub fn as_text(&self) -> String {
        match self.port {
            PortRule::Any => format!("{}://{}:*", self.scheme, self.host),
            PortRule::Exact(port) => format!("{}://{}:{port}", self.scheme, self.host),
        }
    }
}

impl fmt::Display for AllowedOrigin {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.as_text())
    }
}

/// A validated `Origin` header value (RFC 6454 serialization).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OriginHeader {
    scheme: String,
    host: String,
    port: u16,
}

impl OriginHeader {
    /// Parses a browser `Origin` value. `null` and anything malformed is
    /// rejected: an opaque origin is never allowed by this spike.
    pub fn parse(value: &str) -> Option<Self> {
        let parts = split_origin(value)?;
        let port = match parts.port {
            Some(PortRule::Exact(port)) => port,
            Some(PortRule::Any) => return None,
            None => default_port(&parts.scheme)?,
        };
        Some(Self {
            scheme: parts.scheme,
            host: parts.host,
            port,
        })
    }
}

/// The parsed pieces of `scheme://host[:port|:*]`.
struct OriginParts {
    scheme: String,
    host: String,
    port: Option<PortRule>,
}

/// Strict parser shared by the allowlist and the header, so both agree on what
/// an origin is. Bracketed IPv6 hosts are supported; a bare IPv6 literal is not
/// (its colons would be read as a port), and neither are userinfo or paths.
fn split_origin(value: &str) -> Option<OriginParts> {
    let value = value.trim();
    let (scheme, authority) = value.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return None;
    }
    if authority.is_empty() || authority.contains('@') || authority.contains('/') {
        return None;
    }

    let (host, port) = if let Some(rest) = authority.strip_prefix('[') {
        let (host, rest) = rest.split_once(']')?;
        let port = match rest {
            "" => None,
            rest => Some(parse_port(rest.strip_prefix(':')?)?),
        };
        (host.to_owned(), port)
    } else if let Some((host, port)) = authority.rsplit_once(':') {
        // An unbracketed authority holds one colon at most: a second one means
        // a bare IPv6 literal, which cannot be split into host and port.
        if host.contains(':') {
            return None;
        }
        (host.to_owned(), Some(parse_port(port)?))
    } else {
        (authority.to_owned(), None)
    };

    if host.is_empty() {
        return None;
    }

    Some(OriginParts {
        scheme,
        host: host.to_ascii_lowercase(),
        port,
    })
}

fn parse_port(value: &str) -> Option<PortRule> {
    if value == "*" {
        return Some(PortRule::Any);
    }
    // Canonical decimal only: `08080` is not a port a browser serializes, and
    // accepting it would widen an exact-port entry.
    if value.len() > 1 && value.starts_with('0') {
        return None;
    }
    value.parse::<u16>().ok().map(PortRule::Exact)
}

fn default_port(scheme: &str) -> Option<u16> {
    match scheme {
        "http" => Some(80),
        "https" => Some(443),
        _ => None,
    }
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut difference = 0u8;
    for (a, b) in left.iter().zip(right) {
        difference |= a ^ b;
    }
    difference == 0
}

/// Configuration of the Streamable HTTP transport.
pub struct HttpConfig {
    /// Loopback address the spike listens on.
    pub bind: SocketAddr,
    /// Bearer token required on every request to the MCP endpoint.
    pub bearer: BearerToken,
    /// Browser origins allowed to call the endpoint.
    pub allowed_origins: Vec<AllowedOrigin>,
}

impl HttpConfig {
    /// Reads `SPIKE_MCP_*` variables through `get`, so tests need no process
    /// environment.
    pub fn from_vars(get: impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        let token = get(TOKEN_VAR).ok_or(ConfigError::MissingToken)?;
        let bearer = BearerToken::new(&token)?;

        let bind_text = get(BIND_VAR).unwrap_or_else(|| DEFAULT_BIND.to_owned());
        let bind = bind_text
            .trim()
            .parse::<SocketAddr>()
            .map_err(|_| ConfigError::InvalidBind(bind_text.clone()))?;
        if !bind.ip().is_loopback() {
            return Err(ConfigError::NonLoopbackBind(bind));
        }

        let origins_text = get(ORIGINS_VAR).unwrap_or_else(|| DEFAULT_ALLOWED_ORIGINS.to_owned());
        let mut allowed_origins = Vec::new();
        for entry in origins_text.split(',') {
            let entry = entry.trim();
            if entry.is_empty() {
                continue;
            }
            allowed_origins.push(AllowedOrigin::parse(entry)?);
        }
        if allowed_origins.is_empty() {
            return Err(ConfigError::NoAllowedOrigins);
        }

        Ok(Self {
            bind,
            bearer,
            allowed_origins,
        })
    }
}

impl fmt::Debug for HttpConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("HttpConfig")
            .field("bind", &self.bind)
            .field("bearer", &"<redacted>")
            .field("allowed_origins", &self.allowed_origins)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect();
        move |name: &str| map.get(name).cloned()
    }

    #[test]
    fn transport_is_read_from_a_single_argument() {
        assert_eq!(
            Transport::from_args(&["stdio".to_owned()]),
            Ok(Transport::Stdio)
        );
        assert_eq!(
            Transport::from_args(&["http".to_owned()]),
            Ok(Transport::Http)
        );
        assert!(Transport::from_args(&[]).is_err());
        assert!(Transport::from_args(&["serve".to_owned()]).is_err());
    }

    #[test]
    fn a_known_transport_with_extra_arguments_is_not_reported_as_unknown() {
        let error = Transport::from_args(&["http".to_owned(), "--verbose".to_owned()])
            .expect_err("extra arguments are refused");
        assert_eq!(
            error,
            ConfigError::UnexpectedArguments {
                mode: "http".to_owned(),
                extra: "--verbose".to_owned(),
            }
        );
        assert!(!error.to_string().contains("unknown transport"), "{error}");
    }

    #[test]
    fn token_rejects_an_empty_value_and_matches_exactly() {
        assert!(BearerToken::new("   ").is_err());
        let token = BearerToken::new(" spike-not-a-real-token ").expect("valid token");
        assert!(token.matches(b"spike-not-a-real-token"));
        assert!(!token.matches(b"spike-not-a-real-toke"));
        assert!(!token.matches(b"Spike-not-a-real-token"));
        assert!(!token.matches(b""));
    }

    #[test]
    fn allowed_origin_with_a_wildcard_port_matches_any_port() {
        let allowed = AllowedOrigin::parse("http://localhost:*").expect("valid origin");
        let origin = OriginHeader::parse("http://localhost:5173").expect("valid origin");
        assert!(allowed.permits(&origin));
        let default = OriginHeader::parse("http://localhost").expect("valid origin");
        assert!(allowed.permits(&default));
    }

    #[test]
    fn allowed_origin_with_an_exact_port_only_matches_that_port() {
        let allowed = AllowedOrigin::parse("https://app.example.test:8443").expect("valid origin");
        let matching = OriginHeader::parse("https://app.example.test:8443").expect("valid origin");
        let other = OriginHeader::parse("https://app.example.test:5173").expect("valid origin");
        assert!(allowed.permits(&matching));
        assert!(!allowed.permits(&other));
    }

    #[test]
    fn origin_defaults_to_the_scheme_port_and_ignores_case() {
        let allowed = AllowedOrigin::parse("HTTPS://App.Example.Test:443").expect("valid origin");
        let origin = OriginHeader::parse("https://app.example.test").expect("valid origin");
        assert!(allowed.permits(&origin));

        let http_allowed = AllowedOrigin::parse("http://localhost:*").expect("valid origin");
        let http_default = OriginHeader::parse("http://localhost").expect("valid origin");
        assert!(http_allowed.permits(&http_default));
    }

    #[test]
    fn another_scheme_host_or_port_is_not_allowed() {
        let allowed = AllowedOrigin::parse("http://localhost:5173").expect("valid origin");
        for value in [
            "https://localhost:5173",
            "http://evil.example:5173",
            "http://localhost:5174",
        ] {
            let origin = OriginHeader::parse(value).expect("valid origin");
            assert!(!allowed.permits(&origin), "{value} must not be allowed");
        }
    }

    #[test]
    fn opaque_and_malformed_origins_are_rejected() {
        for value in [
            "null",
            "*",
            "localhost:5173",
            "ftp://localhost:21",
            "http://localhost:5173/path",
            "http://user@localhost:5173",
            "http://localhost:not-a-port",
            "http://localhost:08080",
            "http://::1",
            "http://::1:5173",
            "http://",
            "",
        ] {
            assert!(
                OriginHeader::parse(value).is_none(),
                "{value} must be rejected"
            );
        }
    }

    #[test]
    fn ipv6_origins_are_supported() {
        let allowed = AllowedOrigin::parse("http://[::1]:*").expect("valid origin");
        let origin = OriginHeader::parse("http://[::1]:5173").expect("valid origin");
        assert!(allowed.permits(&origin));
    }

    #[test]
    fn an_allowlist_entry_must_use_the_same_canonical_form() {
        assert!(AllowedOrigin::parse("http://::1").is_err());
        assert!(AllowedOrigin::parse("http://localhost:08080").is_err());
        assert!(AllowedOrigin::parse("http://[::1]:8080").is_ok());
    }

    #[test]
    fn config_reads_the_environment_and_refuses_public_binds() {
        let config = HttpConfig::from_vars(env(&[(TOKEN_VAR, EXAMPLE_TOKEN)])).expect("config");
        assert_eq!(config.bind.to_string(), DEFAULT_BIND);
        assert_eq!(config.allowed_origins.len(), 2);

        let public = HttpConfig::from_vars(env(&[
            (TOKEN_VAR, EXAMPLE_TOKEN),
            (BIND_VAR, "0.0.0.0:8765"),
        ]));
        assert!(matches!(public, Err(ConfigError::NonLoopbackBind(_))));

        let missing = HttpConfig::from_vars(env(&[(BIND_VAR, DEFAULT_BIND)]));
        assert!(matches!(missing, Err(ConfigError::MissingToken)));

        let bad_origin = HttpConfig::from_vars(env(&[
            (TOKEN_VAR, EXAMPLE_TOKEN),
            (ORIGINS_VAR, "https://evil.example/path"),
        ]));
        assert!(matches!(bad_origin, Err(ConfigError::InvalidOrigin(_))));
    }

    #[test]
    fn a_token_never_appears_in_the_config_debug_output() {
        let config = HttpConfig::from_vars(env(&[(TOKEN_VAR, EXAMPLE_TOKEN)])).expect("config");
        let rendered = format!("{config:?}");
        assert!(!rendered.contains(EXAMPLE_TOKEN), "{rendered}");
        assert!(rendered.contains("<redacted>"), "{rendered}");
    }
}
