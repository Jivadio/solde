// SPDX-License-Identifier: AGPL-3.0-or-later
//! Trade Republic's unofficial web protocol, as documented by pytr (MIT).
//!
//! Every value here has a provenance note in
//! `docs/spikes/S1-trade-republic.md`. The probe is the thing that checks
//! whether they still hold: nothing here is a promise.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha512};

pub const API_HOST: &str = "https://api.traderepublic.com";
pub const WS_URL: &str = "wss://api.traderepublic.com";
/// Browsers send an `Origin` on a WebSocket handshake; Trade Republic's data
/// calls expect the web app's.
pub const WS_ORIGIN: &str = "https://app.traderepublic.com";

/// Build version of the web frontend (`X-TR-App-Version`). Moves with each
/// deployment; override with `TR_APP_VERSION` when Trade Republic rejects it.
pub const APP_VERSION: &str = "2.2631.13";
/// The web frontend's API client platform (`X-Tr-Platform`).
pub const PLATFORM: &str = "web-pro";
pub const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/146.0.0.0 Safari/537.36";

/// Identifier the client picks for its own `connect` frame.
pub const WS_CONNECT_ID: &str = "31";

/// `/api/v2/auth/web/login` answers with a login process.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginStart {
    pub process_id: Option<String>,
    pub countdown_in_seconds: Option<u64>,
    #[serde(default)]
    pub errors: Vec<ApiError>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApiError {
    pub error_code: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginProcess {
    /// `PENDING`, `CONFIRMED` or `COMPLETED`.
    pub status: Option<String>,
    /// `AUTHENTICATOR_VERIFICATION` when the account uses an authenticator
    /// app instead of the in-app confirmation.
    pub required_action: Option<String>,
    /// Unix seconds, milliseconds or an ISO-8601 string, depending on the
    /// frontend version.
    pub expires_at: Option<Value>,
}

impl LoginProcess {
    pub fn is_confirmed(&self) -> bool {
        matches!(self.status.as_deref(), Some("CONFIRMED" | "COMPLETED"))
    }

    pub fn needs_authenticator(&self) -> bool {
        self.required_action.as_deref() == Some("AUTHENTICATOR_VERIFICATION")
    }
}

/// Trade Republic's own error codes, with a readable meaning (from pytr).
pub fn login_error_message(code: &str) -> &'static str {
    match code {
        "PROCESS_GONE" => "the login request expired, start again",
        "ALREADY_PROCESSED" => "the login request was already used or rejected",
        "NOT_FOUND" => "Trade Republic does not know this login request",
        "TOO_MANY_REQUESTS" => "too many attempts, wait before trying again",
        "VALIDATION_CODE_INVALID" => "the authenticator code is not correct",
        "VALIDATION_CODE_ALREADY_USED" => "that authenticator code was already used",
        _ => "Trade Republic refused the login",
    }
}

/// The base64 JSON device descriptor Trade Republic requires on every web
/// login call (`X-TR-Device-Info`); without it the call answers
/// `400 MISSING_REQUIRED_HEADER`.
pub fn device_info(locale: &str, timezone: &str) -> String {
    let seed = format!(
        "{}|{}|{}|{}",
        host_id(),
        std::env::consts::ARCH,
        std::env::consts::OS,
        env!("CARGO_PKG_VERSION"),
    );
    let digest = Sha512::digest(seed.as_bytes());
    let stable_device_id = digest
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    // The frontend sends the JavaScript `getTimezoneOffset()`: minutes *behind*
    // UTC, i.e. the opposite sign of the usual offset.
    let offset_minutes = -(chrono::Local::now().offset().local_minus_utc() / 60);
    let device = json!({
        "stableDeviceId": stable_device_id,
        "browser": "Chrome",
        "browserVersion": browser_version(),
        "os": std::env::consts::OS,
        "osVersion": "10",
        "timezone": timezone,
        "timezoneOffset": offset_minutes,
        "screen": "1920x1080x24",
        "preferredLanguages": [locale],
        "numberOfCores": std::thread::available_parallelism().map(|cores| cores.get()).unwrap_or(1),
    });
    BASE64.encode(device.to_string())
}

/// One value that stays the same for this installation, as the frontend's
/// canvas fingerprint does. Derived from the machine name, never a MAC address.
fn host_id() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "solde-spike".to_owned())
}

fn browser_version() -> String {
    USER_AGENT
        .split("Chrome/")
        .nth(1)
        .and_then(|rest| rest.split(' ').next())
        .unwrap_or("0")
        .to_owned()
}

pub fn topic_portfolio() -> Value {
    json!({ "type": "portfolio" })
}

/// A cheap read-only topic used as a control: if it answers, the connection and
/// its session are fine and only the probed topic is refused.
pub fn topic_cash() -> Value {
    json!({ "type": "cash" })
}

/// pytr's alternative portfolio topic; it needs the securities account number
/// from `GET /api/v2/auth/account`.
pub fn topic_compact_portfolio(securities_account: &str) -> Value {
    json!({ "type": "compactPortfolioByType", "secAccNo": securities_account })
}

pub fn topic_timeline(after: Option<&str>) -> Value {
    json!({ "type": "timelineTransactions", "after": after })
}

pub fn topic_ticker(isin: &str, exchange: &str) -> Value {
    json!({ "type": "ticker", "id": format!("{isin}.{exchange}") })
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
                index += count;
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
        // Keep the first 24 chars, skip the old value, append the new one.
        let delta = "=24\t-1\t+2%7D";
        assert_eq!(
            apply_delta(previous, delta),
            "{\"type\":\"ticker\",\"last\":2}"
        );

        // Segments are percent-encoded.
        assert_eq!(apply_delta("AB", "=2\t+%22x%22"), "AB\"x\"");
    }

    #[test]
    fn percent_decoding_handles_plus_and_bad_escapes() {
        assert_eq!(percent_decode("a+b"), "a b");
        assert_eq!(percent_decode("%22x%22"), "\"x\"");
        assert_eq!(percent_decode("100%"), "100%");
    }

    #[test]
    fn device_info_is_base64_json() {
        let encoded = device_info("fr", "Europe/Paris");
        let decoded = BASE64.decode(encoded).expect("base64");
        let value: Value = serde_json::from_slice(&decoded).expect("json");
        assert_eq!(value["browser"], "Chrome");
        assert_eq!(value["preferredLanguages"][0], "fr");
        assert_eq!(value["timezone"], "Europe/Paris");
    }
}
