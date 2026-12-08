// SPDX-License-Identifier: AGPL-3.0-or-later
//! The login journal: one line per `login`, `relogin` or `precheck` run, kept
//! in the private state directory (`journal.json`, `0600`), and the `report`
//! that reads it back to answer the three facts of the conditional go
//! (S2 § 0, § 7):
//!
//! 1. is a second factor announced **before** the password is sent?
//! 2. are the keypad images stable per digit across sessions?
//! 3. how long does the device trust last after a Sécur'Pass?
//!
//! An entry holds a time, the command, a short fingerprint of the device id,
//! protocol codes (factor types, SCA signals, `amr`) and the SHA-256 of each
//! keypad image in the order the bank sent them. **Never** an identifier, a
//! password, a keypad position, a digit, a cookie or a token: with no
//! position, the image hashes say nothing about the password.
//!
//! The report prints durations relative to the first entry or to the last
//! Sécur'Pass, never a date.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::Result;
use crate::login::LoginTrace;
use crate::protocol;
use crate::session;

const JOURNAL_FILE: &str = "journal.json";

/// Which command produced an entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Command {
    Login,
    Relogin,
    Precheck,
}

impl Command {
    fn name(self) -> &'static str {
        match self {
            Self::Login => "login",
            Self::Relogin => "relogin",
            Self::Precheck => "precheck",
        }
    }
}

/// How a run ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ending {
    /// Logged in after a Sécur'Pass validated in the app.
    Securpass,
    /// Logged in with the password and nothing else.
    PasswordOnly,
    /// The tree granted a session without asking for any factor.
    NoFactor,
    /// `relogin` stopped before the password: the first step announced more.
    StoppedBeforePassword,
    /// `relogin` stopped after the password: a second factor came only then.
    StoppedAfterPassword,
    /// `precheck` read the first step and stopped, by design.
    Announced,
    /// The run failed (refusal, protocol change, wrong positions, timeout).
    Failed,
}

/// How `login::interactive` returned, without its payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunResult {
    Failed,
    Prechecked,
    Stopped,
    LoggedIn,
}

impl Ending {
    /// The ending of a run. A stop is "after the password" as soon as the
    /// password was sent, whatever the next step looked like: a step with no
    /// `factors` is exactly the unknown shape fact 1 must not miss.
    pub fn of(result: RunResult, trace: &LoginTrace) -> Self {
        match result {
            RunResult::Failed => Self::Failed,
            RunResult::Prechecked => Self::Announced,
            RunResult::Stopped if trace.password_sent => Self::StoppedAfterPassword,
            RunResult::Stopped => Self::StoppedBeforePassword,
            RunResult::LoggedIn if trace.securpass => Self::Securpass,
            RunResult::LoggedIn if trace.no_factor => Self::NoFactor,
            RunResult::LoggedIn => Self::PasswordOnly,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Securpass => "Sécur'Pass",
            Self::PasswordOnly => "password only",
            Self::NoFactor => "no factor",
            Self::StoppedBeforePassword => "stopped before the password",
            Self::StoppedAfterPassword => "stopped after the password",
            Self::Announced => "precheck",
            Self::Failed => "failed",
        }
    }
}

/// One run. See the module documentation for what may go in here.
#[derive(Clone, Serialize, Deserialize)]
pub struct Entry {
    /// RFC 3339, UTC.
    pub at: String,
    pub command: Command,
    /// First 12 hex characters of SHA-256(termId): tells devices apart
    /// without keeping the id itself in the journal.
    pub device: String,
    /// The run started from a fresh device id and an empty cookie jar.
    #[serde(default)]
    pub new_device: bool,
    /// The run started without the saved cookie jar (`login` always does).
    #[serde(default)]
    pub fresh_cookies: bool,
    /// Factors the first step announced, before any password.
    #[serde(default)]
    pub before_password: Vec<String>,
    /// SCA signals of the first step; empty means "a password and nothing
    /// else" (`protocol::Announced::sca_signals`).
    #[serde(default)]
    pub signals: Vec<String>,
    /// The password submit returned: the bank has the password.
    #[serde(default)]
    pub password_sent: bool,
    /// Factors of the step that followed the password, if one did.
    #[serde(default)]
    pub after_password: Vec<String>,
    /// SCA signals of that step (`protocol::Announced::sca_signals`): set
    /// even when it carried no `factors`.
    #[serde(default)]
    pub after_signals: Vec<String>,
    pub ending: Ending,
    /// `amr` of the as-ext `id_token`, when the run logged in.
    #[serde(default)]
    pub amr: Vec<String>,
    /// SHA-256 of each keypad image, in the order the bank sent them.
    #[serde(default)]
    pub keypad: Vec<String>,
}

impl Entry {
    /// Builds the entry of a run from what it saw. `term_id` is only hashed.
    pub fn from_run(
        command: Command,
        term_id: &str,
        new_device: bool,
        fresh_cookies: bool,
        trace: &LoginTrace,
        ending: Ending,
        amr: Vec<String>,
    ) -> Self {
        Self {
            at: Utc::now().to_rfc3339(),
            command,
            device: device_fingerprint(term_id),
            new_device,
            fresh_cookies,
            before_password: trace.before_password.clone(),
            signals: trace.signals.clone(),
            password_sent: trace.password_sent,
            after_password: trace.after_password.clone(),
            after_signals: trace.after_signals.clone(),
            ending,
            amr,
            keypad: trace
                .keypad
                .as_ref()
                .map(|keypad| keypad.hashes.clone())
                .unwrap_or_default(),
        }
    }

    fn time(&self) -> Option<DateTime<Utc>> {
        DateTime::parse_from_rfc3339(&self.at)
            .ok()
            .map(|when| when.with_timezone(&Utc))
    }

    /// Second factors that came after the password. A `PASSWORD` coming back
    /// is a wrong password, not a second factor.
    fn factors_after_password(&self) -> Vec<&str> {
        self.after_password
            .iter()
            .map(String::as_str)
            .filter(|factor| *factor != "PASSWORD")
            .collect()
    }

    /// The password was sent. Entries written before `password_sent` existed
    /// only show it through a step after the password.
    fn sent_password(&self) -> bool {
        self.password_sent || !self.after_password.is_empty()
    }

    /// A callbacks step other than the password one followed the password:
    /// a second factor in any shape, with or without `factors`. A `PASSWORD`
    /// coming back (a wrong password) has no SCA signal and does not count.
    fn second_step_after_password(&self) -> bool {
        self.sent_password()
            && (!self.factors_after_password().is_empty()
                || !self.after_signals.is_empty()
                || self.ending == Ending::StoppedAfterPassword
                || self.ending == Ending::Securpass)
    }

    /// The run really met a second factor: a factor other than `PASSWORD` in
    /// the first step, a step after the password, or a Sécur'Pass.
    fn met_second_factor(&self) -> bool {
        self.before_password
            .iter()
            .any(|factor| factor != "PASSWORD")
            || self.second_step_after_password()
            || self.ending == Ending::Securpass
    }

    /// The run shows a device the bank trusts: logged in with no second factor.
    fn trusted(&self) -> bool {
        matches!(self.ending, Ending::PasswordOnly | Ending::NoFactor)
    }
}

/// `sha256(termId)`, shortened: enough to tell devices apart.
pub fn device_fingerprint(term_id: &str) -> String {
    let mut hex = protocol::hex(&Sha256::digest(term_id.as_bytes()));
    hex.truncate(12);
    hex
}

#[derive(Default, Serialize, Deserialize)]
pub struct Journal {
    #[serde(default)]
    pub entries: Vec<Entry>,
}

impl Journal {
    pub fn path(state_dir: &Path) -> PathBuf {
        state_dir.join(JOURNAL_FILE)
    }

    pub fn load(state_dir: &Path) -> Result<Self> {
        match std::fs::read_to_string(Self::path(state_dir)) {
            Ok(text) => Ok(serde_json::from_str(&text)?),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(err) => Err(err.into()),
        }
    }

    pub fn save(&self, state_dir: &Path) -> Result<()> {
        session::create_private_dir(state_dir)?;
        let text = serde_json::to_string_pretty(self)?;
        session::write_private(&Self::path(state_dir), text.as_bytes())
    }

    /// Appends one entry and saves the file.
    pub fn append(state_dir: &Path, entry: Entry) -> Result<()> {
        let mut journal = Self::load(state_dir)?;
        journal.entries.push(entry);
        journal.save(state_dir)
    }

    /// Entries in time order; unreadable times are dropped.
    fn timeline(&self) -> Vec<(DateTime<Utc>, &Entry)> {
        let mut timeline: Vec<_> = self
            .entries
            .iter()
            .filter_map(|entry| entry.time().map(|when| (when, entry)))
            .collect();
        timeline.sort_by_key(|(when, _)| *when);
        timeline
    }
}

// ---------------------------------------------------------------------------
// Fact 1: announced before the password?

#[derive(Debug, PartialEq, Eq)]
pub enum Announcement {
    /// No run met a second factor yet: run `login --new-device`.
    NotMeasured,
    /// Some first steps carried signals, but no run met a second factor:
    /// the signals are not shown to mean one yet.
    Unconfirmed { runs: usize },
    /// Every second factor seen was announced by the first step; `runs`
    /// counts the runs that met one.
    Holds { runs: usize },
    /// At least one second factor came only after a first step that asked
    /// for a password and nothing else: the condition fails.
    Fails { runs: usize },
}

pub fn announcement(journal: &Journal) -> Announcement {
    let only_after = journal
        .entries
        .iter()
        .filter(|entry| entry.signals.is_empty() && entry.second_step_after_password())
        .count();
    let announced = journal
        .entries
        .iter()
        .filter(|entry| !entry.signals.is_empty() && entry.met_second_factor())
        .count();
    let with_signals = journal
        .entries
        .iter()
        .filter(|entry| !entry.signals.is_empty())
        .count();
    if only_after > 0 {
        Announcement::Fails { runs: only_after }
    } else if announced > 0 {
        Announcement::Holds { runs: announced }
    } else if with_signals > 0 {
        Announcement::Unconfirmed { runs: with_signals }
    } else {
        Announcement::NotMeasured
    }
}

/// First steps seen on a trusted device (runs that logged in with no second
/// factor). For the signal to tell trusted from untrusted, these must carry
/// none: otherwise an unattended run would always stop.
#[derive(Debug, PartialEq, Eq)]
pub struct TrustedFirstSteps {
    pub runs: usize,
    pub with_signals: usize,
}

pub fn trusted_first_steps(journal: &Journal) -> TrustedFirstSteps {
    let trusted: Vec<&Entry> = journal
        .entries
        .iter()
        .filter(|entry| entry.trusted())
        .collect();
    TrustedFirstSteps {
        runs: trusted.len(),
        with_signals: trusted
            .iter()
            .filter(|entry| !entry.signals.is_empty())
            .count(),
    }
}

// ---------------------------------------------------------------------------
// Fact 2: keypad images stable per digit?

#[derive(Debug, PartialEq, Eq)]
pub enum KeypadVerdict {
    /// Fewer than two keypads recorded.
    NotEnough,
    /// Every keypad held the same set of distinct images: each digit always
    /// has the same image, a stored image-to-digit mapping types the password.
    Stable,
    /// The images changed between sessions (or repeated within one).
    Unstable,
}

#[derive(Debug, PartialEq, Eq)]
pub struct KeypadStability {
    pub samples: usize,
    /// Distinct images across every sample.
    pub distinct: usize,
    /// Images present in every sample.
    pub common: usize,
    /// Samples whose set of images equals the first one.
    pub same_set: usize,
    /// Distinct orders seen: more than one means the keys are shuffled.
    pub layouts: usize,
    /// Samples with a repeated image inside one keypad.
    pub with_duplicates: usize,
    pub verdict: KeypadVerdict,
}

pub fn keypad_stability(journal: &Journal) -> KeypadStability {
    let samples: Vec<&Vec<String>> = journal
        .entries
        .iter()
        .map(|entry| &entry.keypad)
        .filter(|keypad| !keypad.is_empty())
        .collect();
    let sets: Vec<BTreeSet<&String>> = samples.iter().map(|keys| keys.iter().collect()).collect();
    let distinct = sets.iter().flatten().collect::<BTreeSet<_>>().len();
    let common = match sets.split_first() {
        Some((first, rest)) => first
            .iter()
            .filter(|hash| rest.iter().all(|set| set.contains(*hash)))
            .count(),
        None => 0,
    };
    let same_set = sets
        .first()
        .map(|first| sets.iter().filter(|set| *set == first).count())
        .unwrap_or(0);
    let layouts = samples.iter().collect::<BTreeSet<_>>().len();
    let with_duplicates = samples
        .iter()
        .zip(&sets)
        .filter(|(keys, set)| keys.len() != set.len())
        .count();
    let verdict = if samples.len() < 2 {
        KeypadVerdict::NotEnough
    } else if same_set == samples.len() && with_duplicates == 0 {
        KeypadVerdict::Stable
    } else {
        KeypadVerdict::Unstable
    };
    KeypadStability {
        samples: samples.len(),
        distinct,
        common,
        same_set,
        layouts,
        with_duplicates,
        verdict,
    }
}

// ---------------------------------------------------------------------------
// Fact 3: how long does the device trust last?

/// What one run says about the trust of its device.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Evidence {
    /// A Sécur'Pass was validated: the trust (re)starts here.
    Anchor,
    /// The device was trusted: logged in without a second factor.
    Trusted,
    /// The device was not trusted any more: a second factor was asked.
    Untrusted,
    /// Says nothing (a failure, or a precheck that only saw a password).
    None,
}

fn evidence(entry: &Entry) -> Evidence {
    match entry.ending {
        Ending::Securpass => Evidence::Anchor,
        Ending::PasswordOnly | Ending::NoFactor => Evidence::Trusted,
        Ending::StoppedAfterPassword | Ending::StoppedBeforePassword => Evidence::Untrusted,
        // A precheck that announces a second factor shows a device the bank
        // no longer trusts; one that only shows a password proves nothing
        // until fact 1 holds.
        Ending::Announced if !entry.signals.is_empty() => Evidence::Untrusted,
        // A failed run that met a step after the password (one the probe
        // could not handle) still met a second factor.
        Ending::Failed if entry.second_step_after_password() => Evidence::Untrusted,
        Ending::Announced | Ending::Failed => Evidence::None,
    }
}

/// The trust that followed one Sécur'Pass, on one device. Ages in seconds
/// since that Sécur'Pass.
#[derive(Debug, PartialEq, Eq)]
pub struct TrustWindow {
    /// Device label (`d1`, `d2`... in order of appearance).
    pub device: String,
    /// Age of the Sécur'Pass since the first journal entry.
    pub starts_at: i64,
    /// Ages of the runs that logged in without a second factor.
    pub trusted: Vec<i64>,
    /// Age of the first run that met a second factor again, if any.
    pub ended: Option<i64>,
    /// Longest gap between two runs that kept the trust (the Sécur'Pass
    /// included).
    pub longest_gap: Option<i64>,
    /// Gap just before the end: `ended` minus the last run that kept the
    /// trust (or minus the Sécur'Pass when none did).
    pub break_gap: Option<i64>,
}

/// What a closed or open window says about the kind of trust.
#[derive(Debug, PartialEq, Eq)]
pub enum TrustShape {
    /// Still trusted at the last run.
    Open { at_least: i64 },
    /// It broke after a gap no longer than one it had already survived, so
    /// it cannot slide with each login: counted from the Sécur'Pass, it
    /// lasted between `last` and `ended`.
    Fixed { last: i64, ended: i64 },
    /// It broke after its longest gap. Either reading fits: fixed, lasting
    /// between `last` and `ended` from the Sécur'Pass; or sliding, with a
    /// window between `longest_gap` (kept) and `break_gap` (lost) since the
    /// previous login.
    Undetermined {
        last: i64,
        ended: i64,
        longest_gap: Option<i64>,
        break_gap: i64,
    },
}

impl TrustWindow {
    pub fn shape(&self) -> Option<TrustShape> {
        let last = self.trusted.last().copied().unwrap_or(0);
        let Some(ended) = self.ended else {
            return self
                .trusted
                .last()
                .map(|&at_least| TrustShape::Open { at_least });
        };
        let break_gap = self.break_gap.unwrap_or(ended - last);
        Some(match self.longest_gap {
            Some(longest) if break_gap <= longest => TrustShape::Fixed { last, ended },
            longest_gap => TrustShape::Undetermined {
                last,
                ended,
                longest_gap,
                break_gap,
            },
        })
    }
}

pub fn trust_windows(journal: &Journal) -> Vec<TrustWindow> {
    let timeline = journal.timeline();
    let Some((origin, _)) = timeline.first().copied() else {
        return Vec::new();
    };
    let labels = device_labels(journal);
    let mut windows: Vec<TrustWindow> = Vec::new();
    // Index of the open window per device, with the time of its Sécur'Pass
    // and of the last run that kept the trust.
    let mut open: BTreeMap<&str, (usize, DateTime<Utc>, DateTime<Utc>)> = BTreeMap::new();
    for (when, entry) in &timeline {
        let device = entry.device.as_str();
        match evidence(entry) {
            Evidence::Anchor => {
                if let Some((index, anchor, last)) = open.remove(device)
                    && windows[index].ended.is_none()
                {
                    // A Sécur'Pass asked again on the same device: the trust
                    // had ended.
                    windows[index].ended = Some(seconds(anchor, *when));
                    windows[index].break_gap = Some(seconds(last, *when));
                }
                windows.push(TrustWindow {
                    device: labels.get(device).cloned().unwrap_or_default(),
                    starts_at: seconds(origin, *when),
                    trusted: Vec::new(),
                    ended: None,
                    longest_gap: None,
                    break_gap: None,
                });
                open.insert(device, (windows.len() - 1, *when, *when));
            }
            Evidence::Trusted => {
                if let Some((index, anchor, last)) = open.get_mut(device) {
                    let window = &mut windows[*index];
                    if window.ended.is_none() {
                        window.trusted.push(seconds(*anchor, *when));
                        let gap = seconds(*last, *when);
                        window.longest_gap = Some(window.longest_gap.map_or(gap, |g| g.max(gap)));
                        *last = *when;
                    }
                }
            }
            Evidence::Untrusted => {
                if let Some((index, anchor, last)) = open.get(device) {
                    let window = &mut windows[*index];
                    if window.ended.is_none() {
                        window.ended = Some(seconds(*anchor, *when));
                        window.break_gap = Some(seconds(*last, *when));
                    }
                }
            }
            Evidence::None => {}
        }
    }
    windows
}

fn seconds(from: DateTime<Utc>, to: DateTime<Utc>) -> i64 {
    to.signed_duration_since(from).num_seconds()
}

/// `d1`, `d2`... per device fingerprint, in order of appearance.
fn device_labels(journal: &Journal) -> BTreeMap<&str, String> {
    let mut labels = BTreeMap::new();
    for (_, entry) in journal.timeline() {
        let next = labels.len() + 1;
        labels
            .entry(entry.device.as_str())
            .or_insert_with(|| format!("d{next}"));
    }
    labels
}

/// A duration for the report: hours under two days, days above.
pub fn span(seconds: i64) -> String {
    let hours = seconds as f64 / 3600.0;
    if hours.abs() < 48.0 {
        format!("{hours:.1} h")
    } else {
        format!("{:.1} d", hours / 24.0)
    }
}

// ---------------------------------------------------------------------------
// The report.

/// The Markdown report of the journal, ready for § 4.5 of the study.
pub fn render(journal: &Journal) -> String {
    let mut out = String::new();
    let timeline = journal.timeline();
    let labels = device_labels(journal);

    out.push_str("#### Login journal\n\n");
    if timeline.is_empty() {
        out.push_str(
            "No run recorded yet: `login`, `relogin` and `precheck` each add one entry.\n",
        );
        return out;
    }
    let origin = timeline[0].0;
    out.push_str(
        "| # | When | Command | Device | First step (before the password) | After the password | Ending | amr | Keypad |\n\
         |---|---|---|---|---|---|---|---|---|\n",
    );
    for (index, (when, entry)) in timeline.iter().enumerate() {
        let device = labels
            .get(entry.device.as_str())
            .cloned()
            .unwrap_or_default();
        let device = match (entry.new_device, entry.fresh_cookies) {
            (true, _) => format!("{device} (new)"),
            (false, true) => format!("{device} (no cookies)"),
            (false, false) => device,
        };
        let first = if entry.before_password.is_empty() && entry.signals.is_empty() {
            "-".to_owned()
        } else if entry.signals.is_empty() {
            format!("{} only", entry.before_password.join(", "))
        } else {
            format!(
                "[{}]; signals: {}",
                entry.before_password.join(", "),
                entry.signals.join("; ")
            )
        };
        let factors = entry.factors_after_password();
        let after = if !factors.is_empty() {
            factors.join(", ")
        } else if !entry.after_signals.is_empty() {
            format!("signals: {}", entry.after_signals.join("; "))
        } else if entry.password_sent {
            "sent".to_owned()
        } else {
            "-".to_owned()
        };
        out.push_str(&format!(
            "| {} | +{} | `{}` | {} | {} | {} | {} | {} | {} |\n",
            index + 1,
            span(seconds(origin, *when)),
            entry.command.name(),
            device,
            escape(&first),
            escape(&after),
            entry.ending.name(),
            if entry.amr.is_empty() {
                "-".to_owned()
            } else {
                entry.amr.join(", ")
            },
            if entry.keypad.is_empty() {
                "-".to_owned()
            } else {
                format!("{} keys", entry.keypad.len())
            },
        ));
    }

    out.push_str("\n#### Fact 1: a second factor is announced before the password\n\n");
    out.push_str(&match announcement(journal) {
        Announcement::NotMeasured => "**Not measured yet.** No run met a second factor. Run \
             `login --new-device` once (it costs one Sécur'Pass): the journal records whether \
             the first step announced it.\n"
            .to_owned(),
        Announcement::Unconfirmed { runs } => format!(
            "**Not measured yet.** {runs} first step(s) carried signals, but no run met a \
             second factor, so they are not shown to announce one. Run `login --new-device` \
             once (it costs one Sécur'Pass).\n"
        ),
        Announcement::Holds { runs } => format!(
            "**Holds on the runs recorded.** {runs} run(s) met a second factor that the first \
             step had announced, before any password; none met one only after the password.\n"
        ),
        Announcement::Fails { runs } => format!(
            "**Fails.** {runs} run(s) met a step after the password (a second factor, in \
             whatever shape), following a first step that asked for a password and nothing \
             else. An unattended run could not stop before the push: condition 1 of the \
             conditional go is not met.\n"
        ),
    });
    let trusted = trusted_first_steps(journal);
    out.push_str(&if trusted.runs == 0 {
        "\nNo trusted-device run yet (a login with no second factor): whether its first step \
         is free of signals is not known.\n"
            .to_owned()
    } else if trusted.with_signals == 0 {
        format!(
            "\nThe first step of every trusted-device run ({}) carried no signal: the signal \
             tells a trusted device from one the bank no longer trusts.\n",
            trusted.runs
        )
    } else {
        format!(
            "\n**Warning:** {} of {} trusted-device run(s) had signals in the first step, yet \
             logged in with no second factor: the signal does not tell trusted from untrusted, \
             and an unattended run that stops on it would always stop.\n",
            trusted.with_signals, trusted.runs
        )
    });

    let keypad = keypad_stability(journal);
    out.push_str("\n#### Fact 2: keypad images stable per digit\n\n");
    out.push_str(&format!(
        "- keypads recorded: {}\n- distinct images across them: {}\n- images present in \
         every keypad: {}\n- keypads with the same set of images as the first: {}\n- \
         distinct key orders: {}\n- keypads with a repeated image: {}\n\n",
        keypad.samples,
        keypad.distinct,
        keypad.common,
        keypad.same_set,
        keypad.layouts,
        keypad.with_duplicates
    ));
    out.push_str(match keypad.verdict {
        KeypadVerdict::NotEnough => {
            "**Not measured yet.** At least two keypads are needed: `precheck` records one \
             without sending any password.\n"
        }
        KeypadVerdict::Stable => {
            "**Stable.** Every keypad held the same images: each digit always comes with the \
             same image, so a mapping learned once types the password.\n"
        }
        KeypadVerdict::Unstable => {
            "**Not stable.** The images changed between sessions: a connector would have to \
             recognise the digits in the images (OCR or perceptual matching), not look them \
             up.\n"
        }
    });

    out.push_str("\n#### Fact 3: how long the device trust lasts\n\n");
    let windows = trust_windows(journal);
    if windows.is_empty() {
        out.push_str(
            "**Not measured yet.** No Sécur'Pass recorded: the trust is measured from one \
             (`login`), then with `relogin` at +1 day, +7 days, +30 days and +90 days.\n",
        );
        return out;
    }
    out.push_str(
        "| Sécur'Pass | Device | Logins without a second factor (age) | Longest gap kept | Second factor again | Gap before it | Reading |\n\
         |---|---|---|---|---|---|---|\n",
    );
    for window in &windows {
        let trusted = if window.trusted.is_empty() {
            "-".to_owned()
        } else {
            window
                .trusted
                .iter()
                .map(|age| format!("+{}", span(*age)))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let reading = match window.shape() {
            None => "no password-only login yet".to_owned(),
            Some(TrustShape::Open { at_least }) => {
                format!("at least {} (still trusted)", span(at_least))
            }
            Some(TrustShape::Fixed { last, ended }) => format!(
                "fixed: lasted between {} and {} from the Sécur'Pass",
                span(last),
                span(ended)
            ),
            Some(TrustShape::Undetermined {
                last,
                ended,
                longest_gap,
                break_gap,
            }) => {
                let fixed = if window.trusted.is_empty() {
                    format!("fixed: gone before {}", span(ended))
                } else {
                    format!(
                        "fixed: lasted between {} and {} from the Sécur'Pass",
                        span(last),
                        span(ended)
                    )
                };
                let sliding = match longest_gap {
                    Some(longest) => format!(
                        "sliding: a window between {} and {} since the previous login",
                        span(longest),
                        span(break_gap)
                    ),
                    None => format!(
                        "sliding: a window under {} since the previous login",
                        span(break_gap)
                    ),
                };
                format!("fixed or sliding: undetermined ({fixed}; or {sliding})")
            }
        };
        out.push_str(&format!(
            "| +{} | {} | {} | {} | {} | {} | {} |\n",
            span(window.starts_at),
            window.device,
            trusted,
            window
                .longest_gap
                .map(span)
                .unwrap_or_else(|| "-".to_owned()),
            window
                .ended
                .map(|age| format!("+{}", span(age)))
                .unwrap_or_else(|| "-".to_owned()),
            window.break_gap.map(span).unwrap_or_else(|| "-".to_owned()),
            reading
        ));
    }
    out.push_str(
        "\nAges count from the Sécur'Pass. A trust that breaks after a gap no longer than \
         one it already survived cannot slide with each login: it is **fixed**, counted from \
         the Sécur'Pass. A trust that breaks only after its longest gap fits both readings \
         (**undetermined**): to tell them apart, keep logins a few days apart past the last \
         login it survived, so the next break comes after a short gap.\n",
    );
    out
}

fn escape(text: &str) -> String {
    text.replace('|', "\\|")
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: i64 = 1_700_000_000;
    const HOUR: i64 = 3600;
    const DAY: i64 = 24 * HOUR;

    fn keys(prefix: &str, order: &[usize]) -> Vec<String> {
        order.iter().map(|n| format!("{prefix}{n:02}")).collect()
    }

    fn entry(offset: i64, command: Command, device: &str, ending: Ending) -> Entry {
        let at = DateTime::from_timestamp(BASE + offset, 0)
            .expect("a valid fake time")
            .to_rfc3339();
        Entry {
            at,
            command,
            device: device.to_owned(),
            new_device: false,
            fresh_cookies: false,
            before_password: vec!["PASSWORD".to_owned()],
            signals: Vec::new(),
            password_sent: false,
            after_password: Vec::new(),
            after_signals: Vec::new(),
            ending,
            amr: Vec::new(),
            keypad: Vec::new(),
        }
    }

    fn journal(entries: Vec<Entry>) -> Journal {
        Journal { entries }
    }

    /// A trace whose first step asked for a password and nothing else, the
    /// password sent, then a fictional step with no `factors` at all.
    fn trace_with_a_bare_step_after_the_password(step: serde_json::Value) -> LoginTrace {
        let protocol::Step::Callbacks(callbacks) =
            protocol::parse_step(&step).expect("parse the fake step")
        else {
            panic!("expected callbacks");
        };
        let mut trace = LoginTrace {
            first_step_read: true,
            before_password: vec!["PASSWORD".to_owned()],
            password_sent: true,
            ..LoginTrace::default()
        };
        trace.read_after_password(&protocol::announced(&callbacks));
        trace
    }

    fn bare_confirmation() -> serde_json::Value {
        serde_json::json!({
            "authId": "fake-auth-id",
            "callbacks": [
                { "type": "ConfirmationCallback",
                  "output": [{ "name": "prompt", "value": "Action" },
                             { "name": "options", "value": ["submit", "cancel"] }],
                  "input": [{ "name": "IDToken1", "value": 0 }] }
            ]
        })
    }

    fn polling_wait() -> serde_json::Value {
        serde_json::json!({
            "authId": "fake-auth-id",
            "callbacks": [
                { "type": "PollingWaitCallback",
                  "output": [{ "name": "waitTime", "value": "3000" }] }
            ]
        })
    }

    #[test]
    fn a_relogin_stopped_by_a_bare_step_after_the_password_fails_fact_one() {
        let trace = trace_with_a_bare_step_after_the_password(bare_confirmation());
        assert!(trace.after_password.is_empty());
        assert!(!trace.after_signals.is_empty());
        let ending = Ending::of(RunResult::Stopped, &trace);
        assert_eq!(ending, Ending::StoppedAfterPassword);
        let relogin = Entry::from_run(
            Command::Relogin,
            "fake-term-id",
            false,
            false,
            &trace,
            ending,
            Vec::new(),
        );
        assert_eq!(
            announcement(&journal(vec![relogin])),
            Announcement::Fails { runs: 1 }
        );
    }

    #[test]
    fn a_relogin_stopped_before_the_password_stays_before() {
        let trace = LoginTrace {
            first_step_read: true,
            before_password: vec!["PASSWORD".to_owned(), "SECURPASS".to_owned()],
            signals: vec!["factor SECURPASS".to_owned()],
            ..LoginTrace::default()
        };
        assert_eq!(
            Ending::of(RunResult::Stopped, &trace),
            Ending::StoppedBeforePassword
        );
    }

    #[test]
    fn a_login_failing_on_an_unknown_step_after_the_password_fails_fact_one() {
        let trace = trace_with_a_bare_step_after_the_password(polling_wait());
        let ending = Ending::of(RunResult::Failed, &trace);
        assert_eq!(ending, Ending::Failed);
        let mut login = Entry::from_run(
            Command::Login,
            "fake-term-id",
            false,
            true,
            &trace,
            ending,
            Vec::new(),
        );
        login.at = entry(5 * DAY, Command::Login, "x", Ending::Failed).at;
        let device = login.device.clone();
        let entries = vec![
            entry(0, Command::Login, &device, Ending::Securpass),
            entry(DAY, Command::Relogin, &device, Ending::PasswordOnly),
            login,
        ];
        let journal = journal(entries);
        assert_eq!(announcement(&journal), Announcement::Fails { runs: 1 });
        // The failed run met a second factor: it also ends the trust.
        assert_eq!(trust_windows(&journal)[0].ended, Some(5 * DAY));
    }

    #[test]
    fn signals_without_any_second_factor_do_not_hold_fact_one() {
        let mut precheck = entry(0, Command::Precheck, "aaa", Ending::Announced);
        precheck.signals = vec!["phase.state SMS_HINT".to_owned()];
        assert_eq!(
            announcement(&journal(vec![precheck])),
            Announcement::Unconfirmed { runs: 1 }
        );
    }

    #[test]
    fn a_trusted_run_with_signals_is_flagged() {
        let mut login = entry(0, Command::Login, "aaa", Ending::Securpass);
        login.before_password = vec!["PASSWORD".to_owned(), "SECURPASS".to_owned()];
        login.signals = vec!["factor SECURPASS".to_owned()];
        let mut noisy = entry(DAY, Command::Login, "aaa", Ending::PasswordOnly);
        noisy.signals = vec!["callback TextOutputCallback".to_owned()];
        let clean = entry(2 * DAY, Command::Relogin, "aaa", Ending::PasswordOnly);
        let journal = journal(vec![login, noisy, clean]);
        assert_eq!(announcement(&journal), Announcement::Holds { runs: 1 });
        assert_eq!(
            trusted_first_steps(&journal),
            TrustedFirstSteps {
                runs: 2,
                with_signals: 1
            }
        );
        assert!(render(&journal).contains("**Warning:** 1 of 2"));
    }

    #[test]
    fn a_break_after_the_longest_gap_is_undetermined() {
        // Fixed 45 days and sliding 25 days both write this journal.
        let mut after = entry(
            60 * DAY,
            Command::Relogin,
            "aaa",
            Ending::StoppedAfterPassword,
        );
        after.password_sent = true;
        after.after_password = vec!["SECURPASS".to_owned()];
        let journal = journal(vec![
            entry(0, Command::Login, "aaa", Ending::Securpass),
            entry(DAY, Command::Relogin, "aaa", Ending::PasswordOnly),
            entry(7 * DAY, Command::Relogin, "aaa", Ending::PasswordOnly),
            entry(30 * DAY, Command::Relogin, "aaa", Ending::PasswordOnly),
            after,
        ]);
        let windows = trust_windows(&journal);
        assert_eq!(windows[0].longest_gap, Some(23 * DAY));
        assert_eq!(windows[0].break_gap, Some(30 * DAY));
        assert_eq!(
            windows[0].shape(),
            Some(TrustShape::Undetermined {
                last: 30 * DAY,
                ended: 60 * DAY,
                longest_gap: Some(23 * DAY),
                break_gap: 30 * DAY,
            })
        );
        let out = render(&journal);
        assert!(out.contains("fixed or sliding: undetermined"), "{out}");
        assert!(
            out.contains("lasted between 30.0 d and 60.0 d from the Sécur'Pass"),
            "{out}"
        );
        assert!(
            out.contains("a window between 23.0 d and 30.0 d since the previous login"),
            "{out}"
        );
    }

    #[test]
    fn a_break_after_a_short_gap_is_fixed() {
        let mut after = entry(
            33 * DAY,
            Command::Relogin,
            "aaa",
            Ending::StoppedAfterPassword,
        );
        after.password_sent = true;
        after.after_signals = vec!["no factor announced".to_owned()];
        let journal = journal(vec![
            entry(0, Command::Login, "aaa", Ending::Securpass),
            entry(DAY, Command::Relogin, "aaa", Ending::PasswordOnly),
            entry(7 * DAY, Command::Relogin, "aaa", Ending::PasswordOnly),
            entry(30 * DAY, Command::Relogin, "aaa", Ending::PasswordOnly),
            after,
        ]);
        assert_eq!(
            trust_windows(&journal)[0].shape(),
            Some(TrustShape::Fixed {
                last: 30 * DAY,
                ended: 33 * DAY
            })
        );
        assert!(render(&journal).contains("fixed: lasted between 30.0 d and 33.0 d"));
    }

    #[test]
    fn a_securpass_after_a_password_only_first_step_fails_fact_one() {
        let mut login = entry(0, Command::Login, "aaa", Ending::Securpass);
        login.after_password = vec!["SECURPASS".to_owned()];
        assert_eq!(
            announcement(&journal(vec![login])),
            Announcement::Fails { runs: 1 }
        );
    }

    #[test]
    fn a_securpass_announced_by_the_first_step_holds_fact_one() {
        let mut login = entry(0, Command::Login, "aaa", Ending::Securpass);
        login.before_password = vec!["SECURPASS".to_owned()];
        login.signals = vec!["factor SECURPASS".to_owned()];
        let relogin = entry(DAY, Command::Relogin, "aaa", Ending::PasswordOnly);
        assert_eq!(
            announcement(&journal(vec![login, relogin])),
            Announcement::Holds { runs: 1 }
        );
    }

    #[test]
    fn a_wrong_password_is_not_a_second_factor() {
        let mut relogin = entry(0, Command::Relogin, "aaa", Ending::Failed);
        relogin.after_password = vec!["PASSWORD".to_owned()];
        assert_eq!(
            announcement(&journal(vec![relogin])),
            Announcement::NotMeasured
        );
    }

    #[test]
    fn the_same_images_in_another_order_are_stable() {
        let mut first = entry(0, Command::Precheck, "aaa", Ending::Announced);
        first.keypad = keys("img", &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9]);
        let mut second = entry(HOUR, Command::Precheck, "aaa", Ending::Announced);
        second.keypad = keys("img", &[3, 9, 0, 1, 7, 2, 8, 5, 4, 6]);
        let stability = keypad_stability(&journal(vec![first, second]));
        assert_eq!(stability.verdict, KeypadVerdict::Stable);
        assert_eq!(stability.distinct, 10);
        assert_eq!(stability.common, 10);
        assert_eq!(stability.layouts, 2);
    }

    #[test]
    fn a_changed_image_is_unstable() {
        let mut first = entry(0, Command::Precheck, "aaa", Ending::Announced);
        first.keypad = keys("img", &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9]);
        let mut second = entry(HOUR, Command::Precheck, "aaa", Ending::Announced);
        second.keypad = keys("img", &[0, 1, 2, 3, 4, 5, 6, 7, 8, 10]);
        let stability = keypad_stability(&journal(vec![first, second]));
        assert_eq!(stability.verdict, KeypadVerdict::Unstable);
        assert_eq!(stability.distinct, 11);
        assert_eq!(stability.common, 9);
        assert_eq!(stability.same_set, 1);
    }

    #[test]
    fn one_keypad_is_not_enough() {
        let mut first = entry(0, Command::Login, "aaa", Ending::Securpass);
        first.keypad = keys("img", &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9]);
        assert_eq!(
            keypad_stability(&journal(vec![first])).verdict,
            KeypadVerdict::NotEnough
        );
    }

    #[test]
    fn the_trust_window_closes_on_the_first_second_factor() {
        let mut after = entry(
            31 * DAY,
            Command::Relogin,
            "aaa",
            Ending::StoppedAfterPassword,
        );
        after.after_password = vec!["SECURPASS".to_owned()];
        let entries = vec![
            entry(0, Command::Login, "aaa", Ending::Securpass),
            entry(DAY, Command::Relogin, "aaa", Ending::PasswordOnly),
            // A precheck showing only a password says nothing.
            entry(3 * DAY, Command::Precheck, "aaa", Ending::Announced),
            entry(7 * DAY, Command::Relogin, "aaa", Ending::PasswordOnly),
            after,
            // After the window closed, nothing changes it.
            entry(32 * DAY, Command::Relogin, "aaa", Ending::PasswordOnly),
        ];
        let windows = trust_windows(&journal(entries));
        assert_eq!(
            windows,
            vec![TrustWindow {
                device: "d1".to_owned(),
                starts_at: 0,
                trusted: vec![DAY, 7 * DAY],
                ended: Some(31 * DAY),
                longest_gap: Some(6 * DAY),
                break_gap: Some(24 * DAY),
            }]
        );
    }

    #[test]
    fn devices_are_tracked_apart_and_a_new_securpass_reopens_the_trust() {
        let entries = vec![
            entry(0, Command::Login, "aaa", Ending::Securpass),
            entry(HOUR, Command::Login, "bbb", Ending::Securpass),
            entry(2 * DAY, Command::Relogin, "bbb", Ending::PasswordOnly),
            entry(10 * DAY, Command::Login, "aaa", Ending::Securpass),
            entry(11 * DAY, Command::Relogin, "aaa", Ending::PasswordOnly),
        ];
        let windows = trust_windows(&journal(entries));
        assert_eq!(windows.len(), 3);
        assert_eq!(windows[0].device, "d1");
        assert_eq!(windows[0].ended, Some(10 * DAY));
        assert!(windows[0].trusted.is_empty());
        assert_eq!(windows[1].device, "d2");
        assert_eq!(windows[1].trusted, vec![2 * DAY - HOUR]);
        assert_eq!(windows[2].trusted, vec![DAY]);
        assert_eq!(windows[2].ended, None);
    }

    #[test]
    fn a_precheck_that_announces_a_factor_ends_the_trust() {
        let mut precheck = entry(40 * DAY, Command::Precheck, "aaa", Ending::Announced);
        precheck.signals = vec!["factor SECURPASS".to_owned()];
        let entries = vec![
            entry(0, Command::Login, "aaa", Ending::Securpass),
            entry(30 * DAY, Command::Relogin, "aaa", Ending::PasswordOnly),
            precheck,
        ];
        let out = render(&journal(entries));
        assert!(out.contains("lasted between 30.0 d and 40.0 d"), "{out}");
    }

    #[test]
    fn the_report_shows_no_date_and_no_fingerprint() {
        let mut login = entry(0, Command::Login, "abcdef123456", Ending::Securpass);
        login.after_password = vec!["SECURPASS".to_owned()];
        login.amr = vec!["password".to_owned(), "securpass".to_owned()];
        login.keypad = keys("img", &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9]);
        let out = render(&journal(vec![
            login,
            entry(
                2 * DAY,
                Command::Relogin,
                "abcdef123456",
                Ending::PasswordOnly,
            ),
        ]));
        assert!(!out.contains("abcdef123456"), "{out}");
        assert!(!out.contains("img0"), "{out}");
        assert!(!out.contains("2023"), "{out}");
        assert!(out.contains("| d1 |"), "{out}");
        assert!(out.contains("**Fails.**"), "{out}");
        assert!(out.contains("at least 2.0 d (still trusted)"), "{out}");
    }

    #[test]
    fn an_entry_holds_only_the_documented_fields() {
        let trace = LoginTrace {
            first_step_read: true,
            before_password: vec!["PASSWORD".to_owned()],
            ..LoginTrace::default()
        };
        let entry = Entry::from_run(
            Command::Precheck,
            "fake-term-id",
            false,
            false,
            &trace,
            Ending::Announced,
            Vec::new(),
        );
        let value = serde_json::to_value(&entry).expect("serialize");
        let fields: BTreeSet<&str> = value
            .as_object()
            .expect("an object")
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            fields,
            BTreeSet::from([
                "at",
                "command",
                "device",
                "new_device",
                "fresh_cookies",
                "before_password",
                "signals",
                "password_sent",
                "after_password",
                "after_signals",
                "ending",
                "amr",
                "keypad",
            ])
        );
        assert!(!value.to_string().contains("fake-term-id"));
        assert_eq!(entry.device.len(), 12);
    }

    #[cfg(unix)]
    #[test]
    fn appending_keeps_the_journal_owner_only() {
        use std::os::unix::fs::PermissionsExt as _;

        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("a clock after 1970")
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("bp-spike-journal-{}-{nanos}", std::process::id()));
        let first = entry(0, Command::Login, "aaa", Ending::Securpass);
        let second = entry(DAY, Command::Relogin, "aaa", Ending::PasswordOnly);
        Journal::append(&dir, first).expect("append");
        Journal::append(&dir, second).expect("append");
        let loaded = Journal::load(&dir).expect("load");
        let mode = std::fs::metadata(Journal::path(&dir))
            .expect("metadata")
            .permissions()
            .mode()
            & 0o777;
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(loaded.entries.len(), 2);
        assert_eq!(mode, 0o600);
    }
}
