// SPDX-License-Identifier: AGPL-3.0-or-later
//! Trade Republic's unofficial web protocol, as measured by the S1 spike
//! (`docs/spikes/S1-trade-republic.md`) and pytr (MIT).
//!
//! Trade Republic publishes no API: every value here is an observation, and
//! may change without notice. That is why the connector is `Experimental`.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::Deserialize;
use serde_json::{Value, json};
use solde_connector_sdk::http::Url;
use solde_connector_sdk::{Clock, ConnectorError, DateTime, NaiveDate, NaiveDateTime, Utc};

pub const API_HOST: &str = "https://api.traderepublic.com";
pub const WS_URL: &str = "wss://api.traderepublic.com";
/// Browsers send an `Origin` on a WebSocket handshake; Trade Republic's data
/// calls expect the web app's.
pub const WS_ORIGIN: &str = "https://app.traderepublic.com";

/// Build version of the web frontend (`X-Tr-App-Version`). Trade Republic
/// moves it with each deployment; a release of this connector must update it
/// when the bank starts refusing the old one.
pub const APP_VERSION: &str = "2.2631.13";
/// The web frontend's API client platform (`X-Tr-Platform`).
pub const PLATFORM: &str = "web-pro";
pub const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) \
    AppleWebKit/537.36 (KHTML, like Gecko) Chrome/146.0.0.0 Safari/537.36";

/// Identifier the client picks for its own `connect` frame.
pub const WS_CONNECT_ID: &str = "31";

/// Safety net against a bank that never stops paginating the timeline.
pub const MAX_PAGES: usize = 50;
/// How many frames one subscription may receive before it answers.
pub const MAX_FRAMES_PER_ANSWER: usize = 200;
/// How many held instruments get a live quote per sync.
pub const MAX_QUOTES: usize = 100;

pub fn api_url(path: &str) -> Result<Url, ConnectorError> {
    // The path is a connector constant, never bank data: still, echo nothing.
    Url::parse(&format!("{API_HOST}{path}")).map_err(|_| ConnectorError::broken("invalid API path"))
}

/// The path of a login process. `process_id` is untrusted bank text that ends
/// up in a URL path, so anything but a plain token is refused: a `..`, a `/`
/// or an encoding could otherwise reach another endpoint.
pub fn login_process_path(process_id: &str) -> Result<String, ConnectorError> {
    let valid = !process_id.is_empty()
        && process_id.len() <= 128
        && process_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_');
    if !valid {
        return Err(ConnectorError::broken(
            "the login answer carries an invalid process id",
        ));
    }
    Ok(format!("/api/v2/auth/web/login/processes/{process_id}"))
}

pub fn ws_url() -> Result<Url, ConnectorError> {
    Url::parse(WS_URL).map_err(|_| ConnectorError::broken("invalid WebSocket URL"))
}

/// `/api/v2/auth/web/login` answers with a login process.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginStart {
    pub process_id: Option<String>,
    #[serde(default)]
    pub errors: Vec<ApiError>,
}

impl LoginStart {
    /// The first refusal code, if the bank refused the login outright.
    pub fn refusal(&self) -> Option<&str> {
        self.errors
            .first()
            .and_then(|error| error.error_code.as_deref())
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApiError {
    pub error_code: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginProcess {
    /// `PENDING`, `CONFIRMED` or `COMPLETED`.
    pub status: Option<String>,
    /// `AUTHENTICATOR_VERIFICATION` when the account uses an authenticator
    /// app instead of the in-app confirmation.
    pub required_action: Option<String>,
    /// Set on a refusal, so an expired process is not mistaken for a broken
    /// connector.
    #[serde(default)]
    pub errors: Vec<ApiError>,
}

impl LoginProcess {
    pub fn is_confirmed(&self) -> bool {
        matches!(self.status.as_deref(), Some("CONFIRMED" | "COMPLETED"))
    }

    pub fn needs_authenticator(&self) -> bool {
        self.required_action.as_deref() == Some("AUTHENTICATOR_VERIFICATION")
    }

    /// The first refusal code, when the bank answered with an error body.
    pub fn refusal(&self) -> Option<&str> {
        self.errors
            .first()
            .and_then(|error| error.error_code.as_deref())
    }
}

/// The base64 JSON device descriptor Trade Republic requires on every web
/// login call (`X-Tr-Device-Info`); without it the call answers
/// `400 MISSING_REQUIRED_HEADER`.
///
/// The frontend derives `stableDeviceId` from a canvas fingerprint. A
/// connector cannot read the host's identity (and must not): the id is random,
/// generated once per connection and kept in its session, so it is stable
/// across that connection's refreshes and re-logins and never shared with
/// another.
pub fn device_info(clock: &Clock, locale: &str, stable_device_id: &str) -> String {
    let device = json!({
        "stableDeviceId": stable_device_id,
        "browser": "Chrome",
        "browserVersion": browser_version(),
        "os": "Linux",
        "osVersion": "10",
        "timezone": clock.zone_name(),
        "timezoneOffset": clock.timezone_offset_minutes(),
        "screen": "1920x1080x24",
        "preferredLanguages": [locale],
        "numberOfCores": 1,
    });
    BASE64.encode(device.to_string())
}

/// A random device id in the frontend's shape (32 hex characters). It carries
/// no login, no host identity and no credential: the bank only sees a device
/// it can recognise across the sessions of one connection.
pub fn random_device_id() -> String {
    use std::collections::hash_map::RandomState;
    use std::fmt::Write as _;
    use std::hash::{BuildHasher, Hasher};

    let mut id = String::with_capacity(32);
    for _ in 0..2 {
        let mut hasher = RandomState::new().build_hasher();
        hasher.write_u8(0);
        // Writing to a String cannot fail.
        let _ = write!(id, "{:016x}", hasher.finish());
    }
    id
}

fn browser_version() -> String {
    USER_AGENT
        .split("Chrome/")
        .nth(1)
        .and_then(|rest| rest.split(' ').next())
        .unwrap_or("0")
        .to_owned()
}

pub fn topic_timeline(after: Option<&str>) -> Value {
    json!({ "type": "timelineTransactions", "after": after })
}

/// pytr's portfolio topic; it needs the securities account number from
/// `GET /api/v2/auth/account`.
pub fn topic_compact_portfolio(securities_account: &str) -> Value {
    json!({ "type": "compactPortfolioByType", "secAccNo": securities_account })
}

/// The cash account's balance. The S1 spike only measured that it answers;
/// later clients document a list of `{currencyId, amount, …}` objects.
pub fn topic_cash() -> Value {
    json!({ "type": "cash" })
}

/// The (securities, cash) account pairs of one login, with their product
/// type: the only way to tell a PEA (`TAX_WRAPPER`) from a securities
/// account (`DEFAULT`).
pub fn topic_account_pairs() -> Value {
    json!({ "type": "accountPairs" })
}

/// The venue the connector prices an instrument on. The spike measured `LSX`
/// (Lang & Schwarz); a listed instrument names its venues in `exchangeIds`,
/// and LSX wins when present, else the first one.
pub fn topic_ticker(isin: &str, exchange: &str) -> Value {
    json!({ "type": "ticker", "id": format!("{isin}.{exchange}") })
}

/// The instrument details, for its exchange list.
pub fn topic_instrument(isin: &str) -> Value {
    json!({ "type": "instrument", "id": isin })
}

/// Which kind of frame the server sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameCode {
    /// `A`: a full answer.
    Answer,
    /// `D`: a delta against the previous answer of the same subscription.
    Delta,
    /// `C`: the subscription is complete.
    Complete,
    /// `E`: the subscription failed.
    Error,
}

#[derive(Debug)]
pub struct Frame {
    pub subscription: String,
    pub code: FrameCode,
    /// Raw payload (a delta for [`FrameCode::Delta`]).
    pub payload: String,
}

/// Splits `<subscription> <code> <payload>`.
pub fn parse_frame(text: &str) -> Option<Frame> {
    let (subscription, rest) = text.split_once(' ')?;
    let (code, payload) = rest.split_once(' ').unwrap_or((rest, ""));
    let code = match code {
        "A" => FrameCode::Answer,
        "D" => FrameCode::Delta,
        "C" => FrameCode::Complete,
        "E" => FrameCode::Error,
        _ => return None,
    };
    Some(Frame {
        subscription: subscription.to_owned(),
        code,
        payload: payload.trim_start().to_owned(),
    })
}

/// Rebuilds a full payload from the previous one and a `D` frame: tab-separated
/// segments, each `+<encoded text>` (append), `-<n>` (skip `n` chars) or
/// `=<n>` (copy `n` chars).
pub fn apply_delta(previous: &str, delta: &str) -> String {
    let mut out = String::new();
    let mut index = 0usize;
    for segment in delta.split('\t') {
        let Some(sign) = segment.as_bytes().first() else {
            continue;
        };
        match sign {
            b'+' => out.push_str(&percent_decode(&segment[1..])),
            b'-' | b'=' => {
                let count = segment[1..].parse::<usize>().unwrap_or(0);
                if *sign == b'=' {
                    out.extend(previous.chars().skip(index).take(count));
                }
                // A hostile `-<huge>` must not overflow the index (debug
                // builds panic): the end of the payload is a safe bound.
                index = index.saturating_add(count);
            }
            _ => {}
        }
    }
    out
}

/// `%XX` and `+` decoding, as the delta encoding needs.
fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0usize;
    while index < bytes.len() {
        match bytes[index] {
            b'%' if index + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[index + 1..index + 3])
                    .ok()
                    .and_then(|hex| u8::from_str_radix(hex, 16).ok());
                match hex {
                    Some(byte) => {
                        out.push(byte);
                        index += 3;
                    }
                    None => {
                        out.push(b'%');
                        index += 1;
                    }
                }
            }
            b'+' => {
                out.push(b' ');
                index += 1;
            }
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The instant a timeline field holds: epoch seconds or milliseconds,
/// RFC 3339, or the several ISO-8601 variants the web frontend emits.
pub fn parse_instant(value: &Value) -> Option<DateTime<Utc>> {
    if let Some(seconds) = value.as_i64() {
        return if seconds.abs() > 100_000_000_000 {
            DateTime::from_timestamp_millis(seconds)
        } else {
            DateTime::from_timestamp(seconds, 0)
        };
    }
    let text = value.as_str()?.trim();
    if let Ok(instant) = DateTime::parse_from_rfc3339(text) {
        return Some(instant.with_timezone(&Utc));
    }
    // The frontend also writes the offset without a colon (`+0100`), which
    // strict RFC 3339 rejects. Parse it as a full instant so the offset is
    // applied instead of being dropped by the naive formats below.
    if let Ok(instant) = DateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S%.f%z") {
        return Some(instant.with_timezone(&Utc));
    }
    // Offset-less text is read as UTC.
    for format in ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%d %H:%M:%S%.f"] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(text, format) {
            return Some(naive.and_utc());
        }
    }
    NaiveDate::parse_from_str(text, "%Y-%m-%d")
        .ok()
        .and_then(|day| day.and_hms_opt(0, 0, 0))
        .map(|naive| naive.and_utc())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_is_split_into_subscription_code_and_payload() {
        let frame = parse_frame("7 A {\"a\":1}").expect("frame");
        assert_eq!(frame.subscription, "7");
        assert_eq!(frame.code, FrameCode::Answer);
        assert_eq!(frame.payload, "{\"a\":1}");
        assert!(parse_frame("garbage").is_none());
    }

    #[test]
    fn delta_rebuilds_the_previous_payload() {
        let previous = "{\"type\":\"ticker\",\"last\":1}";
        let delta = "=24\t-1\t+2%7D";
        assert_eq!(
            apply_delta(previous, delta),
            "{\"type\":\"ticker\",\"last\":2}"
        );
        assert_eq!(apply_delta("AB", "=2\t+%22x%22"), "AB\"x\"");
    }

    #[test]
    fn instants_cover_the_frontend_variants() {
        let iso = parse_instant(&json!("2026-01-15T09:30:00Z")).expect("rfc 3339");
        assert_eq!(iso.timestamp(), 1_768_469_400);
        assert_eq!(
            parse_instant(&json!("2026-01-15T09:30:00")).map(|d| d.timestamp()),
            Some(1_768_469_400),
            "no offset: the bank means UTC"
        );
        assert_eq!(
            parse_instant(&json!(1_768_469_400_i64)).map(|d| d.timestamp()),
            Some(1_768_469_400)
        );
        assert_eq!(
            parse_instant(&json!(1_768_469_400_000_i64)).map(|d| d.timestamp()),
            Some(1_768_469_400)
        );
        // An offset without a colon is still a full instant: 23:30+0100 is
        // 22:30Z, not 23:30Z.
        assert_eq!(
            parse_instant(&json!("2026-01-14T23:30:00.000+0100")),
            Some(
                DateTime::parse_from_rfc3339("2026-01-14T22:30:00Z")
                    .expect("valid")
                    .with_timezone(&Utc)
            )
        );
        assert!(parse_instant(&json!("not a date")).is_none());
    }

    #[test]
    fn a_process_refusal_carries_its_code() {
        let process: LoginProcess =
            serde_json::from_str(r#"{"status":"PENDING","errors":[{"errorCode":"PROCESS_GONE"}]}"#)
                .expect("json");
        assert_eq!(process.refusal(), Some("PROCESS_GONE"));
        let process: LoginProcess =
            serde_json::from_str(r#"{"status":"CONFIRMED"}"#).expect("json");
        assert_eq!(process.refusal(), None);
    }

    #[test]
    fn a_login_process_path_accepts_a_plain_token_only() {
        assert_eq!(
            login_process_path("abc-123_DEF").expect("a plain token"),
            "/api/v2/auth/web/login/processes/abc-123_DEF"
        );
        for bad in ["", "../x", "a/b", "a?b", "a b"] {
            assert!(login_process_path(bad).is_err(), "{bad:?}");
        }
        assert!(login_process_path(&"a".repeat(129)).is_err(), "too long");
    }

    #[test]
    fn a_huge_delta_skip_does_not_overflow() {
        // `-<usize::MAX>` used to panic in debug builds when added to the index.
        assert_eq!(apply_delta("abc", "=1\t-18446744073709551615\t+Z"), "aZ");
    }

    #[test]
    fn device_info_is_base64_json_with_the_clock_zone() {
        let clock = Clock::fixed(NaiveDate::from_ymd_opt(2026, 1, 15).expect("valid"));
        let encoded = device_info(&clock, "en", &random_device_id());
        let decoded = BASE64.decode(encoded).expect("base64");
        let value: Value = serde_json::from_slice(&decoded).expect("json");
        assert_eq!(value["browser"], "Chrome");
        assert_eq!(value["timezone"], "UTC");
        assert_eq!(value["timezoneOffset"], 0);
        assert_eq!(value["preferredLanguages"][0], "en");
        assert_eq!(
            value["stableDeviceId"].as_str().map(str::len),
            Some(32),
            "two 64-bit random halves in hex"
        );
    }

    #[test]
    fn a_device_id_is_random() {
        let first = random_device_id();
        let second = random_device_id();
        assert_eq!(first.len(), 32);
        assert!(first.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(first, second, "a device id is not shared between logins");
    }
}
