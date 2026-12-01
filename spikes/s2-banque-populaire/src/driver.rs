//! The login driver: a child process that owns the browser and speaks JSON lines.
//!
//! The spike never drives a browser itself. `driver/login.mjs` (Playwright) does,
//! and talks to this process over its stdin and stdout:
//!
//! - spike -> driver: `{"cmd":"start","region_label":..,"identifier":..,"allowed_suffix":..,"shots_dir":..}`,
//!   then `{"cmd":"buttons","indexes":[..]}` once the user picked their digits.
//! - driver -> spike: `{"event":"keypad","buttons":10}` (images written to `shots_dir`),
//!   `{"event":"awaiting_approval"}`, then `{"event":"state","cookies":[..],"authorize_params":{..}}`
//!   or `{"event":"error","code":".."}`.
//!
//! The identifier travels over the pipe only: never in argv, never in the environment.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use serde::Deserialize;
use serde_json::json;
use solde_connector_sdk::SecretString;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

use crate::replay::{SessionCookie, SessionState};
use crate::report::LoginFacts;
use crate::site::Site;

/// Longest the user gets between two driver events (keypad shown, approval).
const EVENT_TIMEOUT: Duration = Duration::from_secs(240);
/// A keypad has ten buttons; a code uses 6 to 12 positions.
pub const KEYPAD_BUTTONS: usize = 10;
pub const MIN_POSITIONS: usize = 6;
pub const MAX_POSITIONS: usize = 12;

/// How to start the driver: a program and its arguments (no secret in either).
pub struct DriverCommand {
    pub program: String,
    pub args: Vec<String>,
}

/// What the spike asks the human. Answers are secrets: they are never echoed.
pub trait Prompter: Send {
    fn identifier(&mut self) -> Result<SecretString, String>;
    /// `shots_dir` holds `button-0.png` ... `button-9.png`; return, in order, the
    /// button index showing each digit of the user's code.
    fn keypad_indexes(&mut self, shots_dir: &std::path::Path) -> Result<Vec<usize>, String>;
    fn approval_pending(&mut self);
}

#[derive(Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
enum Event {
    Keypad {
        buttons: usize,
    },
    AwaitingApproval,
    State {
        cookies: Vec<WireCookie>,
        authorize_params: BTreeMap<String, SecretString>,
    },
    Error {
        code: String,
    },
}

#[derive(Deserialize)]
struct WireCookie {
    name: String,
    value: SecretString,
    #[serde(default)]
    domain: String,
}

#[derive(Deserialize)]
struct WireState {
    cookies: Vec<WireCookie>,
    authorize_params: BTreeMap<String, SecretString>,
}

/// Parses the session a remote-browser login left behind (one JSON object:
/// `cookies` and `authorize_params`, the same shape as the driver's `state`
/// event). The error is a fixed code, never the input.
pub fn parse_state(json: &str) -> Result<SessionState, String> {
    let wire: WireState = serde_json::from_str(json).map_err(|_| "BAD_STATE".to_owned())?;
    Ok(SessionState {
        cookies: wire
            .cookies
            .into_iter()
            .map(|c| SessionCookie {
                name: c.name,
                value: c.value,
                domain: c.domain,
            })
            .collect(),
        authorize_params: wire.authorize_params,
    })
}

pub struct Driver;

impl Driver {
    /// Runs the login. The error is a fixed code, never the driver's own text.
    pub async fn login(
        command: &DriverCommand,
        site: &Site,
        region_label: &str,
        prompter: &mut dyn Prompter,
        facts: &mut LoginFacts,
    ) -> Result<SessionState, String> {
        let identifier = prompter.identifier()?;
        let shots = ShotsDir::create()?;
        let mut child = Command::new(&command.program)
            .args(&command.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|_| "DRIVER_SPAWN".to_owned())?;
        let mut stdin = child.stdin.take().ok_or("DRIVER_STDIN")?;
        let stdout = child.stdout.take().ok_or("DRIVER_STDOUT")?;
        let mut lines = BufReader::new(stdout).lines();

        let start = json!({
            "cmd": "start",
            "region_label": region_label,
            "identifier": identifier.expose(),
            "allowed_suffix": site.driver_suffix(),
            "login_url": site.login_url,
            "shots_dir": shots.path(),
        });
        send(&mut stdin, &start).await?;
        drop(identifier);

        loop {
            let line = tokio::time::timeout(EVENT_TIMEOUT, lines.next_line())
                .await
                .map_err(|_| "DRIVER_TIMEOUT".to_owned())?
                .map_err(|_| "DRIVER_READ".to_owned())?
                .ok_or("DRIVER_EXITED")?;
            let event: Event =
                serde_json::from_str(&line).map_err(|_| "DRIVER_PROTOCOL".to_owned())?;
            match event {
                Event::Keypad { buttons } => {
                    facts.keypad_buttons = buttons;
                    if buttons != KEYPAD_BUTTONS {
                        return Err("KEYPAD_SHAPE".into());
                    }
                    let indexes = prompter.keypad_indexes(shots.path())?;
                    if !(MIN_POSITIONS..=MAX_POSITIONS).contains(&indexes.len())
                        || indexes.iter().any(|i| *i >= buttons)
                    {
                        return Err("BAD_KEYPAD_ANSWER".into());
                    }
                    facts.positions_entered = indexes.len();
                    send(&mut stdin, &json!({"cmd": "buttons", "indexes": indexes})).await?;
                }
                Event::AwaitingApproval => prompter.approval_pending(),
                Event::State {
                    cookies,
                    authorize_params,
                } => {
                    return Ok(SessionState {
                        cookies: cookies
                            .into_iter()
                            .map(|c| SessionCookie {
                                name: c.name,
                                value: c.value,
                                domain: c.domain,
                            })
                            .collect(),
                        authorize_params,
                    });
                }
                Event::Error { code } => return Err(safe_code(&code)),
            }
        }
    }
}

async fn send(
    stdin: &mut tokio::process::ChildStdin,
    value: &serde_json::Value,
) -> Result<(), String> {
    let mut line = serde_json::to_vec(value).map_err(|_| "DRIVER_ENCODE".to_owned())?;
    line.push(b'\n');
    stdin
        .write_all(&line)
        .await
        .map_err(|_| "DRIVER_WRITE".to_owned())?;
    stdin.flush().await.map_err(|_| "DRIVER_WRITE".to_owned())
}

/// A driver-supplied code goes into the report only if it looks like a code.
fn safe_code(code: &str) -> String {
    let ok = !code.is_empty()
        && code.len() <= 40
        && code
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_');
    if ok {
        code.to_owned()
    } else {
        "DRIVER_ERROR".into()
    }
}

/// A private temp directory for the keypad pictures, removed on drop.
struct ShotsDir(PathBuf);

impl ShotsDir {
    fn create() -> Result<Self, String> {
        let mut rnd = [0u8; 8];
        getrandom::fill(&mut rnd).map_err(|_| "TMPDIR".to_owned())?;
        let name: String = rnd.iter().map(|b| format!("{b:02x}")).collect();
        let path = std::env::temp_dir().join(format!("s2-keypad-{name}"));
        std::fs::create_dir(&path).map_err(|_| "TMPDIR".to_owned())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700));
        }
        Ok(Self(path))
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for ShotsDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The terminal prompter: no echo for the identifier and the keypad answer.
pub struct TerminalPrompter;

fn read_hidden(prompt: &str) -> Result<String, String> {
    let mut err = std::io::stderr();
    let _ = write!(err, "{prompt}");
    let _ = err.flush();
    let hidden = std::process::Command::new("stty")
        .arg("-echo")
        .stdin(Stdio::inherit())
        .status()
        .is_ok_and(|s| s.success());
    let mut line = String::new();
    let read = std::io::stdin().read_line(&mut line);
    if hidden {
        let _ = std::process::Command::new("stty")
            .arg("echo")
            .stdin(Stdio::inherit())
            .status();
        let _ = writeln!(err);
    }
    read.map_err(|_| "STDIN".to_owned())?;
    Ok(line.trim().to_owned())
}

impl Prompter for TerminalPrompter {
    fn identifier(&mut self) -> Result<SecretString, String> {
        let id = read_hidden("Banque Populaire identifier (hidden): ")?;
        let valid = !id.is_empty()
            && id.len() <= 20
            && id.bytes().all(|b| b.is_ascii_alphanumeric())
            && id.as_bytes()[0].is_ascii_alphabetic();
        if valid {
            Ok(SecretString::new(id))
        } else {
            Err("BAD_IDENTIFIER".into())
        }
    }

    fn keypad_indexes(&mut self, shots_dir: &std::path::Path) -> Result<Vec<usize>, String> {
        let _ = writeln!(
            std::io::stderr(),
            "Keypad pictures: {}/button-0.png .. button-9.png (they change at every login).",
            shots_dir.display()
        );
        let answer = read_hidden(
            "For each digit of your code, in order, type the number (0-9) of the picture \
showing it, no spaces (hidden): ",
        )?;
        answer
            .chars()
            .map(|c| {
                c.to_digit(10)
                    .map(|d| d as usize)
                    .ok_or("BAD_KEYPAD_ANSWER".to_owned())
            })
            .collect()
    }

    fn approval_pending(&mut self) {
        let _ = writeln!(
            std::io::stderr(),
            "Approve the login in your Secur'Pass app now (about 2 minutes)."
        );
    }
}
