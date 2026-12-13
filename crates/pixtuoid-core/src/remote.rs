//! The office over a wire: the handshake that opens a stream, the line a server
//! writes per change, the office a device rebuilds from those lines to render
//! with its own engine, and what a device may ask between them.
//!
//! Not [`SceneState`] itself, which is internal and moves with every release,
//! while a server and a device update on their own schedules. A field crosses
//! only where `project_agent`, `project_daemon`, `project_today` or [`Machine`]
//! names it, and a desk never does: desks follow each device's layout, so it takes its own.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use jiff::civil::Date;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use thiserror::Error;

use crate::AgentId;
use crate::source::decoder::{cwd_basename_label, display_safe, label_prefix_for};
use crate::state::{
    ActivityState, AgentSlot, DaemonInstanceId, DaemonLiveness, DaemonPresence, DaemonRoster,
    DaemonState, EffortObservation, FloorDesk, MAX_FLOORS, SceneState, SlotLabel, Today, ToolKind,
    ToolUse, TurnKey, UsageObservation,
};

mod change;

pub use change::{Changed, Outcome, not_detected, nothing_to_do};

/// The wire version this build writes and reads, as `v` on every hello, reply
/// and office line and in every pairing link: the one field no version may
/// reshape, since a reader takes it before the rest. Within a version a line
/// only gains fields and tags, each held to a sample `just wire-frozen` never
/// lets a change edit; a reader ignores what it doesn't know and maps an
/// unknown tag to its nearest state. A server drops a hello or ask kind it
/// can't name and a device a reply or answer kind, so a new one of any, like
/// any break in a line, a pairing link or the stream's timing ([`HEARTBEAT`],
/// [`SILENCE_LIMIT`]), bumps it, and every pairing or reconnect across it ends
/// in a precise "update" on the side that can act
/// ([`PairLinkError::Incompatible`], [`WireError::Incompatible`]).
pub const VERSION: u32 = 2;

/// The longest line a device may write, its newline included, past which a
/// server ends the connection: a hello is a secret, a name [`Hello::pair`] cuts
/// to fit and a little JSON, an ask less.
pub const MAX_LINE_BYTES: usize = 256;

/// How often a server writes its line however quiet the office.
pub const HEARTBEAT: Duration = Duration::from_secs(15);

/// How long a device waits on a silent stream before taking it for dead: a
/// [`HEARTBEAT`], and a margin for a beat the server's work on it or the line's
/// delivery makes late.
pub const SILENCE_LIMIT: Duration = HEARTBEAT.saturating_add(Duration::from_secs(5));

/// How far a line's clock may stray from the skew already held before it is
/// taken for a clock change rather than delivery latency.
const MAX_CLOCK_DRIFT: Duration = Duration::from_secs(2);

#[derive(Serialize, Deserialize)]
struct Version {
    v: u32,
}

#[derive(Serialize)]
// Named per body, or a hello's keys and a reply's would share one owner.
#[cfg_attr(
    test,
    derive(schemars::JsonSchema),
    schemars(rename = "Versioned<{T}>")
)]
struct Versioned<'a, T> {
    v: u32,
    #[serde(flatten)]
    body: &'a T,
}

/// `body` after this build's [`VERSION`], as one newline-terminated line.
fn versioned_line(body: &impl Serialize) -> serde_json::Result<String> {
    let mut line = serde_json::to_string(&Versioned { v: VERSION, body })?;
    line.push('\n');
    Ok(line)
}

/// `line` as a `T`, once its `v` proves it this build's [`VERSION`].
fn read_versioned<T: DeserializeOwned>(line: &[u8]) -> Result<T, WireError> {
    let Version { v } = serde_json::from_slice(line)?;
    if v != VERSION {
        return Err(WireError::Incompatible { v });
    }
    Ok(serde_json::from_slice(line)?)
}

#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
struct Snapshot {
    now_ms: u64,
    machine: Machine,
    agents: Vec<Agent>,
    daemons: Vec<Daemon>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    today: Option<Day>,
}

/// The machine a server runs on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct Machine {
    /// What the machine's owner named it, display-safe.
    #[serde(deserialize_with = "display_safe_text")]
    name: String,
    os: Os,
}

impl Machine {
    /// `name` made display-safe, running `os`.
    pub fn new(name: &str, os: Os) -> Self {
        Self {
            name: display_safe(name),
            os,
        }
    }

    /// What the machine's owner named it.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// What it runs.
    pub fn os(&self) -> Os {
        self.os
    }
}

/// The OS a server runs. Tagged so `other` can take a newer server's OS.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Os {
    /// macOS.
    Macos,
    /// Linux.
    Linux,
    /// Windows.
    Windows,
    /// One this build doesn't name.
    #[serde(other)]
    Other,
}

impl Os {
    /// The OS this build runs on.
    pub const fn here() -> Self {
        if cfg!(target_os = "macos") {
            Self::Macos
        } else if cfg!(target_os = "linux") {
            Self::Linux
        } else if cfg!(windows) {
            Self::Windows
        } else {
            Self::Other
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
struct Day {
    // schemars 1.2.3's jiff feature is `jiff02`, for jiff 0.2 (its
    // `Cargo.toml:153-157`), so the date's schema is a plain string; the wire
    // stays `"YYYY-MM-DD"` via serde.
    #[cfg_attr(test, schemars(with = "String"))]
    day: Date,
    tokens: u64,
    tool_calls: u64,
}

#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
struct Agent {
    id: AgentId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    parent: Option<AgentId>,
    source: String,
    /// The one project name that leaves the machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cwd_basename: Option<String>,
    activity: Activity,
    state_since_ms: u64,
    created_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    exiting_ms: Option<u64>,
    tool_calls: u32,
    running_ms: u64,
    tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_usage: Option<Usage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    effort: Option<Effort>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    ultracode: bool,
}

/// Tagged so `other` can take a newer server's state
/// (<https://serde.rs/variant-attrs.html>), as are [`Tool`] and [`DaemonActivity`].
#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(tag = "state", rename_all = "snake_case")]
enum Activity {
    Idle,
    Running {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool: Option<Tool>,
    },
    RequiresAction,
    #[serde(other, skip_serializing)]
    Unknown,
}

#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Tool {
    Task,
    Edit,
    Read,
    Bash,
    Search,
    #[serde(other)]
    Other,
}

#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
struct Usage {
    delta: u64,
    at_ms: u64,
}

#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
struct Effort {
    value: String,
    at_ms: u64,
}

#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
struct Daemon {
    source: String,
    instance: String,
    activity: DaemonActivity,
    active_sessions: u32,
    entered_ms: u64,
    last_seen_ms: u64,
}

#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(tag = "state", rename_all = "snake_case")]
enum DaemonActivity {
    Idle,
    Running,
    Degraded,
    Down,
    #[serde(other, skip_serializing)]
    Unknown,
}

impl From<ToolKind> for Tool {
    fn from(kind: ToolKind) -> Self {
        match kind {
            ToolKind::Task => Self::Task,
            ToolKind::Edit => Self::Edit,
            ToolKind::Read => Self::Read,
            ToolKind::Bash => Self::Bash,
            ToolKind::Search => Self::Search,
            ToolKind::Other => Self::Other,
        }
    }
}

impl From<Tool> for ToolKind {
    fn from(tool: Tool) -> Self {
        match tool {
            Tool::Task => Self::Task,
            Tool::Edit => Self::Edit,
            Tool::Read => Self::Read,
            Tool::Bash => Self::Bash,
            Tool::Search => Self::Search,
            Tool::Other => Self::Other,
        }
    }
}

fn epoch_ms(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// No `..`: a field added to [`AgentSlot`] must be ruled in or out here.
fn project_agent(slot: &AgentSlot) -> Agent {
    let AgentSlot {
        agent_id,
        source,
        session_id: _,
        cwd,
        label: _,
        state,
        state_started_at,
        last_event_at: _,
        created_at,
        arrived_at: _,
        exiting_at,
        desk: _,
        tool_call_count,
        running_ms,
        unknown_cwd,
        parent_id,
        pid: _,
        model,
        effort,
        ultracode,
        tokens_used,
        last_usage,
    } = slot;
    Agent {
        id: *agent_id,
        parent: *parent_id,
        source: source.to_string(),
        cwd_basename: (!unknown_cwd).then(|| cwd_basename(cwd)).flatten(),
        activity: match state {
            ActivityState::Idle => Activity::Idle,
            ActivityState::Running { item } => Activity::Running {
                tool: item.as_ref().map(|use_| use_.kind.into()),
            },
            ActivityState::RequiresAction { reason: _ } => Activity::RequiresAction,
        },
        state_since_ms: epoch_ms(*state_started_at),
        created_ms: epoch_ms(*created_at),
        exiting_ms: exiting_at.map(epoch_ms),
        tool_calls: *tool_call_count,
        running_ms: *running_ms,
        tokens: *tokens_used,
        last_usage: last_usage.map(|u| Usage {
            delta: u.delta,
            at_ms: epoch_ms(u.seen_at),
        }),
        model: model.as_deref().map(model_name).map(str::to_owned),
        effort: effort.as_ref().map(|e| Effort {
            value: e.value.to_string(),
            at_ms: epoch_ms(e.seen_at),
        }),
        ultracode: *ultracode,
    }
}

/// `model`, less its directories when it is an absolute path: a relative `a/b`
/// reads as a provider's id.
fn model_name(model: &str) -> &str {
    let path = Path::new(model);
    path.is_absolute()
        .then(|| path.file_name()?.to_str())
        .flatten()
        .unwrap_or(model)
}

/// The one name of `cwd` that crosses the wire, a single display-safe path
/// component, so a server and a device key an agent on the same string: a crafted
/// cwd can be one long component, and no decoder bounds it. `None` when nothing
/// survives.
pub fn cwd_basename(cwd: &Path) -> Option<String> {
    let name = display_safe(&cwd.file_name()?.to_string_lossy());
    Some(Path::new(&name).file_name()?.to_str()?.to_owned())
}

/// Through [`DaemonPresence::display_state`], the one ranking of its axes; a
/// turn's key stays home.
fn project_daemon(source: &str, instance: &DaemonInstanceId, presence: &DaemonPresence) -> Daemon {
    let DaemonPresence {
        liveness: _,
        active_sessions,
        last_seen,
        entered_at,
        in_flight_turns: _,
        current_pid: _,
    } = presence;
    Daemon {
        source: source.to_owned(),
        instance: instance.as_str().to_owned(),
        activity: match presence.display_state() {
            DaemonState::Idle => DaemonActivity::Idle,
            DaemonState::Running => DaemonActivity::Running,
            DaemonState::Degraded => DaemonActivity::Degraded,
            DaemonState::Down => DaemonActivity::Down,
        },
        active_sessions: *active_sessions,
        entered_ms: epoch_ms(*entered_at),
        last_seen_ms: epoch_ms(*last_seen),
    }
}

fn project_today(today: &Today) -> Day {
    let Today {
        day,
        tokens,
        tool_calls,
    } = *today;
    Day {
        day,
        tokens,
        tool_calls,
    }
}

/// `scene` as one newline-terminated wire line from the server on `machine`,
/// stamped with its `now`.
///
/// # Errors
///
/// If JSON encoding fails.
pub fn encode(
    scene: &SceneState,
    machine: &Machine,
    now: SystemTime,
) -> serde_json::Result<String> {
    versioned_line(&Snapshot {
        now_ms: epoch_ms(now),
        machine: machine.clone(),
        agents: scene.agents.values().map(project_agent).collect(),
        daemons: scene
            .daemons()
            .map(|(source, instance, presence)| project_daemon(source, instance, presence))
            .collect(),
        today: scene.today.as_ref().map(project_today),
    })
}

/// The entropy of a pairing code and of a device token.
pub const SECRET_BYTES: usize = 32;

/// SHA-256's output in bytes, which [`PairLink::spki`] carries as hex.
const PIN_BYTES: usize = 32;

/// A link on the site rather than a custom scheme, which "doesn't prevent other
/// apps from registering the same scheme and handling the associated links"
/// ([Apple](https://developer.apple.com/documentation/xcode/defining-a-custom-url-scheme-for-your-app)).
/// Once the site's `.well-known/apple-app-site-association` names the App
/// ([Supporting associated domains](https://developer.apple.com/documentation/xcode/supporting-associated-domains)),
/// tapping it "redirects the link directly to your app"
/// ([universal links](https://developer.apple.com/documentation/xcode/allowing-apps-and-websites-to-link-to-your-content));
/// until then, or with no App installed, it opens the site's page. The fields ride
/// the fragment, which a browser keeps: "the fragment identifier is separated from
/// the rest of the URI prior to a dereference"
/// (<https://www.rfc-editor.org/rfc/rfc3986#section-3.5>).
const PAIR_LINK_PREFIX: &str = concat!(env!("CARGO_PKG_HOMEPAGE"), "/pair/#");

const VERSION_KEY: &str = "v";
const HOST: &str = "host";
const PORT: &str = "port";
/// The key that carries the server's pin, in a pairing link and in the DNS-SD
/// TXT record [`SERVICE_TYPE`] announces it with.
pub const SPKI_KEY: &str = "spki";

/// The DNS-SD service type a server announces itself as
/// (<https://www.rfc-editor.org/rfc/rfc6763#section-7>), and a device browses
/// for: the instance it finds is one it already holds the pin of from a QR,
/// matched by the TXT record's [`SPKI_KEY`] and checked again by TLS.
pub const SERVICE_TYPE: &str = "_pixtuoid._tcp";
const CODE: &str = "code";
const EXPIRES: &str = "expires";

/// What a device scans to reach a server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairLink {
    /// A name or IPv4 address on the local network.
    pub host: String,
    /// The port `host` listens on.
    pub port: u16,
    /// The SHA-256 of the server key's SPKI in uppercase hex, which the TLS
    /// handshake must present: there is no CA to vouch for a server on a LAN.
    pub spki: String,
    /// The one-time code a [`Hello::Pair`] redeems, in uppercase hex.
    pub code: String,
    /// When [`Self::code`] stops redeeming, to the second.
    pub expires: SystemTime,
}

impl fmt::Display for PairLink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            host,
            port,
            spki,
            code,
            expires,
        } = self;
        let expires = expires
            .duration_since(UNIX_EPOCH)
            .map_or(0, |at| at.as_secs());
        write!(
            f,
            "{PAIR_LINK_PREFIX}{VERSION_KEY}={VERSION}&{HOST}={host}&{PORT}={port}&{SPKI_KEY}={spki}&{EXPIRES}={expires}&{CODE}={code}"
        )
    }
}

/// Whether `host` can go in a [`PairLink`]: nothing that could end the field or
/// reach past a host.
pub fn is_host(host: &str) -> bool {
    !host.is_empty()
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
}

/// A string that isn't a [`PairLink`] this build pairs with.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum PairLinkError {
    /// No link a server since the first release a device can pair with writes.
    #[error("not a pixtuoid pairing link")]
    NotALink,
    /// A link a server speaking wire version `v` wrote, read no further: whichever
    /// of it and [`VERSION`] is older names the side to update.
    #[error("a pairing link for wire version {v}, where this build speaks {VERSION}")]
    Incompatible {
        /// The link's version.
        v: u32,
    },
}

impl FromStr for PairLink {
    type Err = PairLinkError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let fragment = text
            .strip_prefix(PAIR_LINK_PREFIX)
            .ok_or(PairLinkError::NotALink)?;
        let field = |key: &str| {
            fragment
                .split('&')
                .find_map(|pair| pair.strip_prefix(key)?.strip_prefix('='))
                .ok_or(PairLinkError::NotALink)
        };
        let hex = |key: &str, bytes: usize| {
            let value = field(key)?;
            let uppercase_hex = |b: u8| matches!(b, b'0'..=b'9' | b'A'..=b'F');
            (value.len() == bytes * 2 && value.bytes().all(uppercase_hex))
                .then(|| value.to_owned())
                .ok_or(PairLinkError::NotALink)
        };
        // Read first, as a server of any version writes it: a format this build
        // doesn't know still names who updates.
        if let Ok(v) = field(VERSION_KEY) {
            let v = v.parse().map_err(|_| PairLinkError::NotALink)?;
            if v != VERSION {
                return Err(PairLinkError::Incompatible { v });
            }
        }
        let host = field(HOST)?;
        if !is_host(host) {
            return Err(PairLinkError::NotALink);
        }
        let port: u16 = field(PORT)?
            .parse()
            .ok()
            .filter(|port| *port != 0)
            .ok_or(PairLinkError::NotALink)?;
        let (spki, code) = (hex(SPKI_KEY, PIN_BYTES)?, hex(CODE, SECRET_BYTES)?);
        let link = Self {
            host: host.to_owned(),
            port,
            spki,
            code,
            expires: field(EXPIRES)?
                .parse()
                .ok()
                .and_then(|secs| UNIX_EPOCH.checked_add(Duration::from_secs(secs)))
                .ok_or(PairLinkError::NotALink)?,
        };
        // A field read twice, or one a server never writes, reads as a forgery.
        (link.to_string() == text)
            .then_some(link)
            .ok_or(PairLinkError::NotALink)
    }
}

/// The first line a device writes, once the TLS handshake is done, as
/// [`Hello::line`]. All it may write after an acceptance is an [`Ask`].
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(tag = "hello", rename_all = "snake_case")]
pub enum Hello {
    /// First contact, redeeming a [`PairLink`]'s code. Built past this crate
    /// only by [`Hello::pair`], which keeps its line inside [`MAX_LINE_BYTES`].
    #[non_exhaustive]
    Pair {
        /// [`PairLink::code`].
        code: String,
        /// What the device calls itself, display-safe.
        #[serde(deserialize_with = "display_safe_text")]
        name: String,
    },
    /// Every later contact.
    Resume {
        /// What [`Reply::Paired`] gave this device.
        token: String,
    },
}

impl Hello {
    /// A [`Hello::Pair`] redeeming `code` for the device called `name`, made
    /// display-safe and cut on a char boundary until its line fits
    /// [`MAX_LINE_BYTES`], which it always can beside a [`PairLink::code`].
    pub fn pair(code: &str, name: &str) -> Self {
        let pair = |name: String| Self::Pair {
            code: code.to_owned(),
            name,
        };
        let fits = |name: &str| {
            (pair(name.to_owned()).line()).is_ok_and(|line| line.len() <= MAX_LINE_BYTES)
        };
        let mut name = display_safe(name);
        while !fits(&name) && name.pop().is_some() {}
        pair(name)
    }

    /// This hello as the line a device writes.
    ///
    /// # Errors
    ///
    /// If JSON encoding fails.
    pub fn line(&self) -> serde_json::Result<String> {
        versioned_line(self)
    }

    /// The hello `line` holds.
    ///
    /// # Errors
    ///
    /// If the device speaks another wire version, for which a server writes
    /// [`version_reply`] and spends nothing; or if the line is malformed.
    pub fn from_line(line: &[u8]) -> Result<Self, WireError> {
        read_versioned(line)
    }
}

/// The server's reply to a [`Hello`], as [`Reply::line`]. Its [`encode`] lines
/// follow an acceptance.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(tag = "reply", rename_all = "snake_case")]
pub enum Reply {
    /// The code was good, and this token stands in for it from now on.
    Paired {
        /// What a device sends as [`Hello::Resume`]; shown once, stored hashed.
        token: String,
    },
    /// The token is still good.
    Resumed,
    /// Pair again: the code was spent or stale, or the token forgotten.
    Refused,
}

impl Reply {
    /// This reply as the line a server writes.
    ///
    /// # Errors
    ///
    /// If JSON encoding fails.
    pub fn line(&self) -> serde_json::Result<String> {
        versioned_line(self)
    }

    /// The reply `line` holds.
    ///
    /// # Errors
    ///
    /// If the server speaks another wire version, which [`version_reply`]
    /// names; or if the line is malformed.
    pub fn from_line(line: &[u8]) -> Result<Self, WireError> {
        read_versioned(line)
    }
}

/// What a server writes in place of a [`Reply`] to a [`Hello`] of another wire
/// version: its [`VERSION`] alone, which a device of any version reads.
///
/// # Errors
///
/// If JSON encoding fails.
pub fn version_reply() -> serde_json::Result<String> {
    let mut line = serde_json::to_string(&Version { v: VERSION })?;
    line.push('\n');
    Ok(line)
}

/// A line a device may write after an accepted [`Hello`], answered in the order
/// asked by one [`Answer`] among the server's [`encode`] lines.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(tag = "ask", rename_all = "snake_case")]
pub enum Ask {
    /// Every agent CLI the server knows, installed on its machine or not.
    Sources,
    /// Connect `source` when `on`, else disconnect it: the state wanted, so a
    /// retry changes nothing more.
    Change {
        /// Its [`SourceRow::id`].
        source: String,
        /// Whether it should be connected.
        on: bool,
    },
}

/// What a server writes for an [`Ask`], so a device that never asks never reads one.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(tag = "answer", rename_all = "snake_case")]
pub enum Answer {
    /// Every agent CLI this server knows, installed or not.
    Sources {
        /// One per CLI.
        rows: Vec<SourceRow>,
    },
    /// What an [`Ask::Change`] did.
    Changed(Changed),
    /// This server doesn't know the source an [`Ask::Change`] names.
    Unsupported,
}

impl Answer {
    /// The answer `line` holds, or `None` for any other line: an [`encode`] line
    /// goes to [`RemoteOffice::apply`], which also refuses a broken one.
    pub fn from_line(line: &[u8]) -> Option<Self> {
        serde_json::from_slice(line).ok()
    }
}

/// One agent CLI the server knows, whether or not it is installed there.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct SourceRow {
    #[serde(deserialize_with = "display_safe_text")]
    id: String,
    #[serde(deserialize_with = "display_safe_text")]
    display_name: String,
    state: SourceState,
    attention: bool,
}

/// A row's text, a stranger's once it has crossed the wire, made safe to
/// display as it is read.
fn display_safe_text<'de, D: Deserializer<'de>>(text: D) -> Result<String, D::Error> {
    String::deserialize(text).map(|text| display_safe(&text))
}

impl SourceRow {
    /// `&'static str`s, so that no text a run reads can cross in a row.
    pub fn new(
        id: &'static str,
        display_name: &'static str,
        state: SourceState,
        attention: bool,
    ) -> Self {
        Self {
            id: id.to_owned(),
            display_name: display_name.to_owned(),
            state,
            attention,
        }
    }

    /// Its registry id.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The name to show for it.
    pub fn display_name(&self) -> &str {
        &self.display_name
    }

    /// Whether it is connected, and whether its CLI is known missing.
    pub fn state(&self) -> SourceState {
        self.state
    }

    /// Whether the server says this source wants a look there.
    pub fn attention(&self) -> bool {
        self.attention
    }
}

/// How a [`SourceRow`] stands. Tagged so `other` can take a newer server's state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SourceState {
    /// Bound, its CLI not known to be missing.
    Connected,
    /// Not bound.
    Disconnected,
    /// Its CLI isn't on this machine.
    NoCli {
        /// Whether its hooks are in all the same: they live in a config, so a
        /// disconnect needs no CLI.
        connected: bool,
    },
    /// A state from a newer server.
    #[serde(other, skip_serializing)]
    Unknown,
}

/// Why a hello, a reply or an office line was refused; [`RemoteOffice::apply`]
/// leaves the office unchanged.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum WireError {
    /// The other side speaks a wire version this build doesn't: the older side
    /// updates.
    #[error("the other side speaks wire version {v}, where this build speaks {VERSION}")]
    Incompatible {
        /// The version the line carries.
        v: u32,
    },
    /// The line isn't one of the version it claims.
    #[error("malformed line")]
    Malformed(#[from] serde_json::Error),
}

/// The office a device rebuilds from a server's lines, ready to render.
#[derive(Debug)]
pub struct RemoteOffice {
    scene: SceneState,
    /// The machine the last line came from; `None` before the first.
    machine: Option<Machine>,
    /// The device's clock minus the server's, in ms; held from line to line.
    skew_ms: Option<i64>,
    /// The agents the last line names.
    named: BTreeSet<AgentId>,
}

impl RemoteOffice {
    /// An empty office with `capacities` desks a floor, the device's own layout.
    pub fn new(capacities: [usize; MAX_FLOORS]) -> Self {
        Self {
            scene: SceneState::new(capacities),
            machine: None,
            skew_ms: None,
            named: BTreeSet::new(),
        }
    }

    /// The office to render, its times on the device's clock.
    pub fn scene(&self) -> &SceneState {
        &self.scene
    }

    /// The machine the last line came from; `None` before the first.
    pub fn machine(&self) -> Option<&Machine> {
        self.machine.as_ref()
    }

    /// Take a new layout at the device's `now`: whoever loses a desk takes a
    /// free one, as on a line, or is unseated.
    pub fn set_capacities(&mut self, capacities: [usize; MAX_FLOORS], now: SystemTime) {
        self.scene.take_capacities(capacities);
        self.seat(|_| Some(now));
    }

    /// Seat the unseated, each walking in from its `arrival`.
    fn seat(&mut self, arrival: impl Fn(&AgentSlot) -> Option<SystemTime>) {
        let named = &self.named;
        self.scene.seat_unseated(
            // One the line no longer names is walking out and lends its desk; a
            // named one keeps it, as its server can still take it back in place.
            |slot| named.contains(&slot.agent_id),
            arrival,
        );
    }

    /// Take one line `encode` wrote, received at the device's `now`. An agent
    /// keeps its desk and arrival from line to line unless it lent the desk
    /// while walking out; one without a desk takes a free one, or is unseated,
    /// and walks in from the `now` of the line it takes one on. One new to the
    /// office arrives at `now` on a line from another machine, at its creation
    /// on a line from the same machine, and never on the first line. A line
    /// from another machine also walks the previous machine's cast out from `now`.
    ///
    /// # Errors
    ///
    /// If the line is another wire version, or malformed.
    pub fn apply(&mut self, line: &[u8], now: SystemTime) -> Result<(), WireError> {
        let Snapshot {
            now_ms,
            machine,
            mut agents,
            daemons,
            today,
        } = read_versioned(line)?;
        let first_line = self.machine.is_none();
        let another_machine = self.machine.as_ref().is_some_and(|held| *held != machine);
        self.machine = Some(machine);

        let skew = self.skew_for(now_ms, now);
        // A time this far ahead means nothing, and near a clock's end it would
        // panic the first `+` that reads it.
        let latest = now + MAX_CLOCK_DRIFT;
        let local = |ms: u64| {
            UNIX_EPOCH
                .checked_add(Duration::from_millis(ms.saturating_add_signed(skew)))
                .filter(|time| *time <= latest)
                .unwrap_or(now)
        };

        agents.sort_by_key(|agent| (agent.created_ms, agent.id));
        if another_machine {
            for slot in self.scene.agents.values_mut() {
                slot.exiting_at.get_or_insert(now);
            }
        }
        self.named = agents.iter().map(|agent| agent.id).collect();
        let named = &self.named;
        // A server drops a slot only once it has walked out (`sweep_exited`), so
        // one walking out here keeps its walk until its own grace ends.
        self.scene.agents.retain(|id, slot| {
            named.contains(id) || slot.exiting_at.is_some() && !slot.walked_out(now)
        });
        let mut new: BTreeMap<AgentId, Option<SystemTime>> = BTreeMap::new();
        for agent in agents {
            let place = match self.scene.agents.get(&agent.id) {
                // One walking out lent its desk once the line stopped naming it,
                // so named again it finds a staying agent there and is reseated.
                Some(slot) => {
                    let lent = slot.exiting_at.is_some()
                        && (self.scene.agents.values()).any(|other| {
                            other.agent_id != slot.agent_id
                                && other.exiting_at.is_none()
                                && other.desk == slot.desk
                        });
                    (slot.desk.filter(|_| !lent), slot.arrived_at)
                }
                // One never seen alive was never in the room to leave it.
                None if agent.exiting_ms.is_some() => continue,
                None => {
                    let arrival = if first_line {
                        None
                    } else if another_machine {
                        Some(now)
                    } else {
                        Some(local(agent.created_ms))
                    };
                    new.insert(agent.id, arrival);
                    (None, None)
                }
            };
            self.scene
                .agents
                .insert(agent.id, inflate_agent(agent, place, &local));
        }
        // One new arrives as above; one seated late walks in now.
        self.seat(|slot| new.get(&slot.agent_id).copied().unwrap_or(Some(now)));

        self.scene.daemons = DaemonRoster::default();
        for daemon in daemons {
            if let Some(instance) = DaemonInstanceId::new(display_safe(&daemon.instance)) {
                let presence = inflate_daemon(&daemon, &local);
                (self.scene.daemons).insert(&display_safe(&daemon.source), instance, presence);
            }
        }

        self.scene.today = today.map(|d| Today::new(d.day, d.tokens, d.tool_calls));
        Ok(())
    }

    /// The skew to read a line sent at `sent_ms` by. Held while it stays within
    /// [`MAX_CLOCK_DRIFT`]: a walk restarts when `state_started_at` moves, so a
    /// line's own latency must not move it.
    fn skew_for(&mut self, sent_ms: u64, now: SystemTime) -> i64 {
        let measured = i64::try_from(epoch_ms(now))
            .unwrap_or(i64::MAX)
            .saturating_sub(i64::try_from(sent_ms).unwrap_or(i64::MAX));
        match self.skew_ms {
            Some(held) if Duration::from_millis(held.abs_diff(measured)) <= MAX_CLOCK_DRIFT => held,
            _ => {
                self.skew_ms = Some(measured);
                measured
            }
        }
    }
}

/// Every string here is a stranger's: the decoders' bounds a scene relies on hold
/// from this one entry.
fn inflate_agent(
    agent: Agent,
    (desk, arrived_at): (Option<FloorDesk>, Option<SystemTime>),
    local: &impl Fn(u64) -> SystemTime,
) -> AgentSlot {
    let source = display_safe(&agent.source);
    let prefix = label_prefix_for(&source);
    let cwd = (agent.cwd_basename.as_deref())
        .and_then(|name| cwd_basename(Path::new(name)))
        .map(PathBuf::from);
    let unknown_cwd = cwd.is_none();
    let cwd = cwd.unwrap_or_default();
    let label = cwd_basename_label(prefix, &cwd).map_or_else(
        || SlotLabel::prefix_fallback(prefix),
        SlotLabel::cwd_derived,
    );
    let state_started_at = local(agent.state_since_ms);
    AgentSlot {
        agent_id: agent.id,
        source: Arc::from(source.as_str()),
        // No session id crosses the wire (`project_agent`).
        session_id: Arc::from(""),
        unknown_cwd,
        cwd: Arc::from(cwd.as_path()),
        label,
        state: match agent.activity {
            Activity::Idle | Activity::Unknown => ActivityState::Idle,
            Activity::Running { tool } => ActivityState::Running {
                item: tool.map(|tool| ToolUse {
                    tool_use_id: None,
                    detail: None,
                    kind: tool.into(),
                }),
            },
            Activity::RequiresAction => ActivityState::RequiresAction { reason: None },
        },
        state_started_at,
        last_event_at: state_started_at,
        created_at: local(agent.created_ms),
        arrived_at,
        exiting_at: agent.exiting_ms.map(local),
        desk,
        tool_call_count: agent.tool_calls,
        running_ms: agent.running_ms,
        parent_id: agent.parent,
        pid: None,
        model: agent.model.as_deref().map(display_safe).map(Arc::from),
        effort: agent
            .effort
            .map(|e| EffortObservation::new(Arc::from(display_safe(&e.value)), local(e.at_ms))),
        ultracode: agent.ultracode,
        tokens_used: agent.tokens,
        last_usage: agent
            .last_usage
            .map(|u| UsageObservation::new(u.delta, local(u.at_ms))),
    }
}

fn inflate_daemon(daemon: &Daemon, local: &impl Fn(u64) -> SystemTime) -> DaemonPresence {
    let last_seen = local(daemon.last_seen_ms);
    let (liveness, running) = match daemon.activity {
        DaemonActivity::Idle | DaemonActivity::Unknown => (DaemonLiveness::UP, false),
        DaemonActivity::Running => (DaemonLiveness::UP, true),
        DaemonActivity::Degraded => (DaemonLiveness::Up { degraded: true }, false),
        DaemonActivity::Down => (DaemonLiveness::Down, false),
    };
    DaemonPresence {
        liveness,
        active_sessions: daemon.active_sessions,
        last_seen,
        entered_at: local(daemon.entered_ms),
        // `display_state` reads Running off the turn set, so one stands in.
        in_flight_turns: running
            .then_some((TurnKey::Seq(0), last_seen))
            .into_iter()
            .collect(),
        current_pid: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::decoder::MAX_DECODED_FIELD_CHARS;
    use serde_json::Value;

    /// The golden line's file, which `just wire-frozen` freezes.
    macro_rules! golden_path {
        () => {
            concat!(env!("CARGO_MANIFEST_DIR"), "/src/remote.golden.json")
        };
    }

    const GOLDEN: &str = include_str!(golden_path!());
    const AT: u64 = 1_800_000_000_000;

    fn day() -> Date {
        jiff::civil::date(2027, 1, 15)
    }

    fn at(ms: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_millis(ms)
    }

    /// `desks` desks, all on the ground floor.
    const fn ground_floor(desks: usize) -> [usize; MAX_FLOORS] {
        let mut capacities = [0; MAX_FLOORS];
        capacities[0] = desks;
        capacities
    }

    const ONE_DESK: [usize; MAX_FLOORS] = ground_floor(1);

    fn caps(desks: usize) -> [usize; MAX_FLOORS] {
        [desks; MAX_FLOORS]
    }

    fn slot(name: &str, state: ActivityState) -> AgentSlot {
        AgentSlot {
            agent_id: AgentId::from_parts("claude-code", name),
            source: Arc::from("claude-code"),
            session_id: Arc::from(format!("session-of-{name}")),
            cwd: Arc::from(Path::new(&format!("/Users/someone/work/{name}"))),
            label: SlotLabel::cwd_derived(format!("cc·{name}")),
            state,
            state_started_at: at(AT - 2_000),
            last_event_at: at(AT - 1_000),
            created_at: at(AT - 60_000),
            arrived_at: Some(at(AT - 60_000)),
            exiting_at: None,
            desk: Some(FloorDesk::new(0, 0)),
            tool_call_count: 3,
            running_ms: 4_000,
            unknown_cwd: false,
            parent_id: None,
            pid: None,
            model: None,
            effort: None,
            ultracode: false,
            tokens_used: 0,
            last_usage: None,
        }
    }

    /// Every wire field and tag, as `remote.golden.json` froze them.
    fn full_scene() -> SceneState {
        let mut scene = SceneState::uniform(4);
        let running = ActivityState::Running {
            item: Some(ToolUse {
                tool_use_id: Some(Arc::from("toolu_1")),
                detail: Some(Arc::from("Edit /Users/someone/work/secret.rs")),
                kind: ToolKind::Edit,
            }),
        };
        let mut lead = slot("lead", running);
        lead.model = Some(Arc::from("some-model"));
        lead.effort = Some(EffortObservation::new(Arc::from("high"), at(AT - 500)));
        lead.tokens_used = 12_000;
        lead.last_usage = Some(UsageObservation::new(800, at(AT - 700)));
        let mut child = slot(
            "child",
            ActivityState::RequiresAction {
                reason: Some(Arc::from("approve rm -rf /Users/someone")),
            },
        );
        child.parent_id = Some(lead.agent_id);
        child.exiting_at = Some(at(AT - 100));
        let mut ghost = slot("ghost", ActivityState::Idle);
        ghost.unknown_cwd = true;
        for s in [lead, child, ghost] {
            scene.agents.insert(s.agent_id, s);
        }
        for (name, kind) in [
            ("task", ToolKind::Task),
            ("read", ToolKind::Read),
            ("bash", ToolKind::Bash),
            ("search", ToolKind::Search),
            ("other", ToolKind::Other),
        ] {
            let item = Some(ToolUse {
                tool_use_id: None,
                detail: None,
                kind,
            });
            let s = slot(name, ActivityState::Running { item });
            scene.agents.insert(s.agent_id, s);
        }
        scene.insert_daemon(
            "openclaw",
            DaemonInstanceId::new("18789").expect("not blank"),
            DaemonPresence {
                liveness: DaemonLiveness::UP,
                active_sessions: 2,
                last_seen: at(AT - 300),
                entered_at: at(AT - 90_000),
                in_flight_turns: std::collections::HashMap::from([(
                    TurnKey::Id(Arc::from("run-1")),
                    at(AT - 300),
                )]),
                current_pid: Some(4242),
            },
        );
        for (instance, liveness) in [
            ("18790", DaemonLiveness::UP),
            ("18791", DaemonLiveness::Up { degraded: true }),
            ("18792", DaemonLiveness::Down),
        ] {
            scene.insert_daemon(
                "openclaw",
                DaemonInstanceId::new(instance).expect("not blank"),
                DaemonPresence {
                    liveness,
                    active_sessions: 0,
                    last_seen: at(AT - 300),
                    entered_at: at(AT - 90_000),
                    in_flight_turns: std::collections::HashMap::new(),
                    current_pid: None,
                },
            );
        }
        scene.today = Some(Today::new(day(), 1_200_000, 38));
        scene
    }

    fn machine() -> Machine {
        Machine::new("studio", Os::Macos)
    }

    /// What a device calls itself in its pair hello.
    const DEVICE: &str = "iPhone";

    fn sent(scene: &SceneState) -> String {
        encode(scene, &machine(), at(AT)).expect("a scene encodes")
    }

    fn received(office: &mut RemoteOffice, scene: &SceneState, device_now: u64) {
        let line = sent(scene);
        office
            .apply(line.as_bytes(), at(device_now))
            .expect("it applies");
    }

    /// `name`'s desk in `office`; `None` while it is unseated.
    fn desk_of(office: &RemoteOffice, name: &str) -> Option<FloorDesk> {
        office.scene().agents[&AgentId::from_parts("claude-code", name)].desk
    }

    fn crowd(names: &[&str]) -> SceneState {
        let mut scene = SceneState::uniform(16);
        for (i, name) in names.iter().enumerate() {
            let mut s = slot(name, ActivityState::Idle);
            s.created_at = at(AT - 1_000 + i as u64);
            scene.agents.insert(s.agent_id, s);
        }
        scene
    }

    #[test]
    fn a_golden_line_applies() {
        let mut office = RemoteOffice::new(caps(4));
        office.apply(GOLDEN.as_bytes(), at(AT)).expect("it applies");
        assert_eq!(office.machine(), Some(&machine()));
        let scene = office.scene();
        let exiting_unseen = 1;
        assert_eq!(scene.agents.len(), 8 - exiting_unseen);
        assert_eq!(scene.daemons().count(), 4);
        assert_eq!(scene.today, Some(Today::new(day(), 1_200_000, 38)));
        let lead = &scene.agents[&AgentId::from_parts("claude-code", "lead")];
        assert_eq!(&*lead.label, "cc·lead");
        assert_eq!(lead.tokens_used, 12_000);
        assert!(matches!(
            lead.state,
            ActivityState::Running {
                item: Some(ToolUse {
                    kind: ToolKind::Edit,
                    ..
                })
            }
        ));
    }

    /// A day with nothing counted sends no field, and a reader drops the number
    /// it held, as it does on a line from a server older than the count.
    #[test]
    fn a_line_with_no_count_gives_no_number() {
        let line = sent(&SceneState::uniform(4));
        assert!(!line.contains("today"), "{line}");

        let mut office = RemoteOffice::new(caps(4));
        received(&mut office, &full_scene(), AT);
        assert!(office.scene().today.is_some());
        office.apply(line.as_bytes(), at(AT)).expect("it applies");
        assert_eq!(office.scene().today, None, "a stale number stays behind");
    }

    #[test]
    fn a_time_past_the_drift_reads_as_now() {
        let drift = MAX_CLOCK_DRIFT.as_millis() as u64;
        for (created, read) in [
            (AT + drift, AT + drift),
            (AT + drift + 1, AT),
            (u64::MAX, AT),
        ] {
            let mut office = RemoteOffice::new(caps(4));
            let mut line: Value = serde_json::from_str(GOLDEN).unwrap();
            for agent in line["agents"].as_array_mut().unwrap() {
                agent["created_ms"] = created.into();
            }
            let line = line.to_string();
            office.apply(line.as_bytes(), at(AT)).expect("it applies");
            let agents = office.scene().agents.values();
            let times: Vec<_> = agents.map(|a| a.created_at).collect();
            let exiting_unseen = 1;
            assert_eq!(times, vec![at(read); 8 - exiting_unseen], "{created}");
        }
    }

    #[test]
    fn a_hostile_line_is_bounded_and_stripped_where_it_enters() {
        let dirty = format!(
            "x\u{1b}[2J\u{202e}{}",
            "y".repeat(MAX_DECODED_FIELD_CHARS * 2)
        );
        let mut line: Value = serde_json::from_str(GOLDEN).unwrap();
        for agent in line["agents"].as_array_mut().unwrap() {
            agent["source"] = dirty.clone().into();
            agent["cwd_basename"] = dirty.clone().into();
            agent["model"] = dirty.clone().into();
            agent["effort"] = serde_json::json!({"value": dirty, "at_ms": AT});
        }
        for daemon in line["daemons"].as_array_mut().unwrap() {
            daemon["source"] = dirty.clone().into();
            daemon["instance"] = dirty.clone().into();
        }
        let line = line.to_string();

        let mut office = RemoteOffice::new(caps(4));
        office.apply(line.as_bytes(), at(AT)).expect("it applies");

        let clean = |text: &str| {
            let is_clean = !text.contains(['\u{1b}', '\u{202e}']);
            assert!(is_clean && text.chars().count() <= MAX_DECODED_FIELD_CHARS + 1);
        };
        let scene = office.scene();
        for agent in scene.agents.values() {
            clean(&agent.source);
            clean(agent.cwd.to_str().unwrap());
            clean(agent.model.as_deref().unwrap());
            clean(&agent.effort.as_ref().unwrap().value);
        }
        for (source, instance, _) in scene.daemons() {
            clean(source);
            clean(instance.as_str());
        }
    }

    /// One agent at a level with ultracode on.
    fn in_ultracode() -> SceneState {
        let mut scene = crowd(&["a"]);
        let slot = (scene.agents.values_mut().next()).expect("a");
        slot.effort = Some(EffortObservation::new(Arc::from("xhigh"), at(AT - 500)));
        slot.ultracode = true;
        scene
    }

    /// Ultracode rides its own field: `effort` stays the level while
    /// ultracode is on, and a receiver reads both back.
    #[test]
    fn ultracode_crosses_the_wire_in_its_own_field_beside_the_level() {
        let id = AgentId::from_parts("claude-code", "a");
        let scene = in_ultracode();
        let line: Value = serde_json::from_str(&sent(&scene)).expect("a line");
        let agent = &line["agents"][0];
        let level = serde_json::json!({"value": "xhigh", "at_ms": AT - 500});
        assert_eq!(
            (&agent["effort"], &agent["ultracode"]),
            (&level, &Value::Bool(true))
        );

        let mut office = RemoteOffice::new(caps(4));
        received(&mut office, &scene, AT);
        let got = &office.scene().agents[&id];
        assert_eq!(got.effort.as_ref().map(|e| &*e.value), Some("xhigh"));
        assert!(got.ultracode);
    }

    #[test]
    fn a_server_sends_the_clean_basename() {
        let dirty = format!("x\u{1b}\u{202e}{}", "y".repeat(MAX_DECODED_FIELD_CHARS * 2));
        let cwd = Path::new("/work").join(dirty);
        let id = AgentId::from_parts("claude-code", "a");
        let mut scene = crowd(&["a"]);
        scene.agents.get_mut(&id).unwrap().cwd = Arc::from(cwd.as_path());

        let line: Value = serde_json::from_str(&sent(&scene)).unwrap();
        let name = line["agents"][0]["cwd_basename"].as_str().unwrap();

        assert_eq!(Some(name), cwd_basename(&cwd).as_deref());
        assert!(!name.contains(['\u{1b}', '\u{202e}']), "{name}");
        assert!(
            name.chars().count() <= MAX_DECODED_FIELD_CHARS + 1,
            "{name}"
        );
    }

    /// A machine's name is the server's own to send clean, as a basename is.
    #[test]
    fn a_server_sends_its_machines_name_clean() {
        let dirty = format!("x\u{1b}\u{202e}{}", "y".repeat(MAX_DECODED_FIELD_CHARS * 2));
        let line: Value = serde_json::from_str(
            &encode(&crowd(&[]), &Machine::new(&dirty, Os::Linux), at(AT)).unwrap(),
        )
        .unwrap();
        let name = line["machine"]["name"].as_str().unwrap();
        assert!(!name.contains(['\u{1b}', '\u{202e}']), "{name}");
        assert!(
            name.chars().count() <= MAX_DECODED_FIELD_CHARS + 1,
            "{name}"
        );
    }

    /// No line a device can reach is without its machine: a server older than
    /// the field wrote links no device pairs with ([`VERSION`]).
    #[test]
    fn a_line_without_its_machine_is_refused() {
        let mut line: Value = serde_json::from_str(GOLDEN).unwrap();
        line.as_object_mut().unwrap().remove("machine");
        let mut office = RemoteOffice::new(caps(4));
        let refused = office.apply(line.to_string().as_bytes(), at(AT));
        assert!(
            matches!(refused, Err(WireError::Malformed(_))),
            "{refused:?}"
        );
        assert_eq!(office.machine(), None);
    }

    /// A link cut short, or under another scheme, is no link: only a version
    /// this build doesn't speak reads as more.
    #[test]
    fn a_cut_or_rehomed_link_is_no_link() {
        let newer = link().to_string();
        let expires = newer.find(&format!("&{EXPIRES}=")).expect("an expiry");
        let to_code = newer[expires..].find(&format!("&{CODE}=")).expect("a code");
        let without_expiry = format!("{}{}", &newer[..expires], &newer[expires + to_code..]);
        let before_code = newer.find(&format!("&{CODE}=")).expect("a code");
        let after = |key: &str| newer.find(&format!("{key}=")).expect("a key") + key.len() + 1;
        for text in [
            &newer.replacen(PAIR_LINK_PREFIX, "pixtuoid://pair?", 1),
            &newer[..before_code],
            &newer[..before_code + CODE.len() + 2 + SECRET_BYTES],
            &newer[..after(EXPIRES)],
            &newer[..after(VERSION_KEY)],
            &without_expiry,
        ] {
            assert_eq!(
                text.parse::<PairLink>(),
                Err(PairLinkError::NotALink),
                "{text}"
            );
        }
    }

    /// A link of another version is read no further than its version, whatever
    /// follows: a device names the side to update even for a format it can't read.
    #[test]
    fn a_link_of_another_version_names_it() {
        for v in [0, VERSION + 1] {
            for rest in [String::new(), "&a-format=to-come".to_owned()] {
                let text = format!("{PAIR_LINK_PREFIX}{VERSION_KEY}={v}{rest}");
                assert_eq!(
                    text.parse::<PairLink>(),
                    Err(PairLinkError::Incompatible { v }),
                    "{text}"
                );
            }
        }
    }

    #[test]
    fn a_basename_with_a_path_in_it_stays_one_component() {
        for (sent, kept) in [
            ("/etc/passwd", Some("passwd")),
            ("../x", Some("x")),
            ("..", None),
            ("/", None),
        ] {
            let mut line: Value = serde_json::from_str(GOLDEN).unwrap();
            line["agents"][0]["cwd_basename"] = sent.into();
            let id: AgentId = serde_json::from_value(line["agents"][0]["id"].clone()).unwrap();
            let line = line.to_string();
            let mut office = RemoteOffice::new(caps(4));
            office.apply(line.as_bytes(), at(AT)).expect("it applies");
            let agent = &office.scene().agents[&id];
            assert_eq!(agent.cwd.to_str(), Some(kept.unwrap_or("")), "{sent}");
            assert_eq!(agent.unknown_cwd, kept.is_none(), "{sent}");
        }
    }

    /// `old`'s every key and value at the same place in `new`: what a reader
    /// built on `old` goes on to read, a tag above all, and a number in its unit.
    fn assert_keeps(old: &Value, new: &Value, at: &str) {
        match (old, new) {
            (Value::Object(old), Value::Object(new)) => {
                for (k, v) in old {
                    let found = new.get(k).unwrap_or_else(|| panic!("{at}.{k} is gone"));
                    assert_keeps(v, found, &format!("{at}.{k}"));
                }
            }
            (Value::Array(old), Value::Array(new)) => {
                assert!(new.len() >= old.len(), "{at} shrank");
                for (i, (o, n)) in old.iter().zip(new).enumerate() {
                    assert_keeps(o, n, &format!("{at}[{i}]"));
                }
            }
            _ => assert_eq!(old, new, "{at} changed"),
        }
    }

    /// A place this build or a sample puts a value: a property at `path` of
    /// its owner (a `$defs` name, or the root's title) under the tag that picks
    /// its `variant`, `[]` standing for every index, or with `tag` a value it
    /// fixes.
    #[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord)]
    struct Key {
        owner: String,
        variant: String,
        path: String,
        tag: Option<String>,
    }

    /// What this build writes as a `W`. Its `title` owns the root's keys, as a
    /// `$defs` name owns its type's in every root that holds it.
    fn written<W: schemars::JsonSchema>() -> Value {
        let generator = schemars::generate::SchemaSettings::default()
            .for_serialize()
            .into_generator();
        serde_json::to_value(generator.into_root_schema_for::<W>()).expect("a schema")
    }

    /// Whether `value` can be an instance of `branch`: it holds every tag there.
    fn fits(branch: &Value, value: &Value) -> bool {
        let fixed = |node: &Value, value: Option<&Value>| {
            node.get("const").is_none_or(|tag| value == Some(tag))
        };
        let mut fields = branch["properties"].as_object().into_iter().flatten();
        fixed(branch, Some(value)) && fields.all(|(name, field)| fixed(field, value.get(name)))
    }

    /// What [`collect`] walks or knows holds no schema: one it doesn't could hide
    /// what this build writes.
    const SCHEMA_KEYWORDS: &[&str] = &[
        "$schema",
        "$defs",
        "$ref",
        "title",
        "description",
        "type",
        "format",
        "minimum",
        "required",
        "properties",
        "items",
        "oneOf",
        "anyOf",
        "allOf",
        "const",
        "enum",
    ];

    /// Every key `node` of `schema` lets this build write, each `at` its place,
    /// or with `held` only those that value holds.
    fn collect(
        schema: &Value,
        node: &Value,
        held: Option<&Value>,
        at: &Key,
        keys: &mut BTreeSet<Key>,
    ) {
        for keyword in node.as_object().into_iter().flat_map(|node| node.keys()) {
            assert!(
                SCHEMA_KEYWORDS.contains(&keyword.as_str()),
                "{at:?}: walk `{keyword}`, or list it if it holds no schema"
            );
        }
        if let Some(def) = node["$ref"]
            .as_str()
            .and_then(|r| r.strip_prefix("#/$defs/"))
        {
            let owner = def.to_owned();
            let at = Key {
                owner,
                ..Key::default()
            };
            collect(schema, &schema["$defs"][def], held, &at, keys);
        }
        let tags = node.get("const").into_iter();
        for tag in tags.chain(node["enum"].as_array().into_iter().flatten()) {
            if held.is_none_or(|v| v == tag) {
                let tag = Some(tag.to_string());
                keys.insert(Key { tag, ..at.clone() });
            }
        }
        for (name, field) in node["properties"].as_object().into_iter().flatten() {
            let field_held = match held {
                None => None,
                Some(held) => match held.get(name) {
                    None => continue,
                    field_held => field_held,
                },
            };
            let path = if at.path.is_empty() {
                name.clone()
            } else {
                format!("{}.{name}", at.path)
            };
            let at = Key { path, ..at.clone() };
            keys.insert(at.clone());
            collect(schema, field, field_held, &at, keys);
        }
        if let Some(items) = node.get("items") {
            let at = Key {
                path: format!("{}[]", at.path),
                ..at.clone()
            };
            match held {
                None => collect(schema, items, None, &at, keys),
                Some(held) => {
                    for item in held.as_array().into_iter().flatten() {
                        collect(schema, items, Some(item), &at, keys);
                    }
                }
            }
        }
        let branches = ["oneOf", "anyOf", "allOf"].map(|of| node[of].as_array());
        for branch in branches.into_iter().flatten().flatten() {
            if held.is_none_or(|v| fits(branch, v)) {
                // A variant's fields are its own: one a sibling variant gains is new.
                let mut fields = branch["properties"].as_object().into_iter().flatten();
                let tag = fields
                    .find_map(|(name, field)| Some(format!("{name}={}", field.get("const")?)));
                let at = Key {
                    variant: tag.unwrap_or_else(|| at.variant.clone()),
                    ..at.clone()
                };
                collect(schema, branch, held, &at, keys);
            }
        }
    }

    /// A frozen sample's keys, and the keys this build writes in its place.
    struct Sample {
        name: &'static str,
        holds: BTreeSet<Key>,
        writes: BTreeSet<Key>,
    }

    impl Sample {
        /// Asserts `new`, this build's write in the sample `name`'s place, keeps
        /// everything a reader reads of `sample`; returns the keys `sample`
        /// holds and every key a `W` can write.
        fn kept<W: schemars::JsonSchema>(name: &'static str, sample: &str, new: &str) -> Self {
            let old: Value = serde_json::from_str(sample).expect(name);
            assert_keeps(&old, &serde_json::from_str(new).expect(name), name);
            let schema = written::<W>();
            let owner = schema["title"].as_str().expect("a title").to_owned();
            let root = Key {
                owner,
                ..Key::default()
            };
            let [mut holds, mut writes] = [BTreeSet::new(), BTreeSet::new()];
            collect(&schema, &schema, Some(&old), &root, &mut holds);
            collect(&schema, &schema, None, &root, &mut writes);
            Self {
                name,
                holds,
                writes,
            }
        }
    }

    /// What a peer wrote beside `GOLDEN`, one sample per file; frozen as
    /// `GOLDEN` is.
    const SAMPLES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../fuzz/seeds/remote");

    fn sample(name: &str) -> String {
        std::fs::read_to_string(Path::new(SAMPLES).join(name)).expect(name)
    }

    /// `text`, the line sample `name`, still applies, and is kept by `scene`,
    /// the scene it was written from.
    fn assert_line(name: &'static str, text: &str, scene: &SceneState) -> Sample {
        let mut office = RemoteOffice::new(caps(4));
        office.apply(text.as_bytes(), at(AT)).expect(name);
        Sample::kept::<Versioned<'_, Snapshot>>(name, text, &sent(scene))
    }

    /// `name`'s sample reads as `value`, the value it was written from, and is
    /// kept by it.
    fn assert_holds<T: PartialEq + fmt::Debug, W: schemars::JsonSchema>(
        name: &'static str,
        value: T,
        read: impl Fn(&[u8]) -> Option<T>,
        write: impl Fn(&T) -> serde_json::Result<String>,
    ) -> Sample {
        let sample = sample(name);
        let read = read(sample.as_bytes());
        assert_eq!(read.as_ref(), Some(&value), "{name} reads as another value");
        Sample::kept::<W>(name, &sample, &write(&value).expect("it encodes"))
    }

    /// Every property and tag this build writes is in a frozen sample too: an App
    /// reads what a build after the first added, which a later one could
    /// otherwise rename unseen.
    #[test]
    fn this_version_reads_and_writes_back_every_sample() {
        let secret = || "A".repeat(SECRET_BYTES * 2);
        let link = PairLink {
            host: "office.local".into(),
            port: 7878,
            spki: "A".repeat(PIN_BYTES * 2),
            code: secret(),
            expires: UNIX_EPOCH + Duration::from_secs(AT / 1000),
        };
        assert_eq!(sample("link").parse(), Ok(link.clone()));
        assert_eq!(link.to_string(), sample("link"));
        let version = format!("{}\n", sample("version"));
        assert_eq!(version_reply().expect("it encodes"), version);

        let hello = |name, value| {
            assert_holds::<_, Versioned<'static, Hello>>(
                name,
                value,
                |b| Hello::from_line(b).ok(),
                Hello::line,
            )
        };
        let reply = |name, value| {
            assert_holds::<_, Versioned<'static, Reply>>(
                name,
                value,
                |b| Reply::from_line(b).ok(),
                Reply::line,
            )
        };
        let ask = |name, value| {
            assert_holds::<_, Ask>(
                name,
                value,
                |b| serde_json::from_slice(b).ok(),
                serde_json::to_string::<Ask>,
            )
        };
        let answer = |name, value| {
            assert_holds::<_, Answer>(
                name,
                value,
                Answer::from_line,
                serde_json::to_string::<Answer>,
            )
        };
        let machine = |name, os| {
            let value = Machine::new("studio", os);
            assert_holds::<_, Machine>(
                name,
                value,
                |b| serde_json::from_slice(b).ok(),
                serde_json::to_string::<Machine>,
            )
        };
        let row = SourceRow::new;
        let changed = |name, changed| answer(name, Answer::Changed(changed));
        let golden = assert_line("GOLDEN", GOLDEN, &full_scene());
        let samples = [
            hello("hello", Hello::pair(&secret(), DEVICE)),
            hello("hello-resume", Hello::Resume { token: secret() }),
            reply("reply", Reply::Paired { token: secret() }),
            reply("reply-resumed", Reply::Resumed),
            reply("reply-refused", Reply::Refused),
            ask("ask", Ask::Sources),
            ask(
                "change",
                Ask::Change {
                    source: "copilot".into(),
                    on: true,
                },
            ),
            answer(
                "answer",
                Answer::Sources {
                    rows: vec![
                        row("codex", "Codex", SourceState::Connected, false),
                        row("grok", "Grok", SourceState::NoCli { connected: true }, true),
                    ],
                },
            ),
            answer(
                "answer-disconnected",
                Answer::Sources {
                    rows: vec![row(
                        "kimi",
                        "Kimi Code CLI",
                        SourceState::Disconnected,
                        false,
                    )],
                },
            ),
            answer(
                "answer-no-cli",
                Answer::Sources {
                    rows: vec![row(
                        "kimi",
                        "Kimi",
                        SourceState::NoCli { connected: false },
                        false,
                    )],
                },
            ),
            answer("answer-unsupported", Answer::Unsupported),
            changed(
                "changed",
                Changed::new(
                    "openclaw",
                    true,
                    Outcome::Connected,
                    true,
                    Some("restart the gateway"),
                    None,
                ),
            ),
            changed(
                "changed-disconnected",
                Changed::new(
                    "codex",
                    false,
                    Outcome::Disconnected,
                    false,
                    None,
                    Some("codex"),
                ),
            ),
            changed(
                "changed-no-op",
                Changed::new("kimi", true, Outcome::NoOp, false, None, None),
            ),
            changed("changed-no-cli", Changed::no_cli("kimi")),
            changed("changed-failed", Changed::failed("kimi", false, false)),
            changed(
                "changed-failed-by-hand",
                Changed::failed("kimi", true, true),
            ),
            machine("machine-linux", Os::Linux),
            machine("machine-windows", Os::Windows),
            machine("machine-other", Os::Other),
            assert_line(
                "office-ultracode",
                &sample("office-ultracode"),
                &in_ultracode(),
            ),
        ];
        let on_disk: BTreeSet<_> = std::fs::read_dir(SAMPLES)
            .expect("the samples")
            .map(|entry| {
                entry
                    .expect("a sample")
                    .file_name()
                    .into_string()
                    .expect("a name")
            })
            .collect();
        let checked = ["link", "version"]
            .into_iter()
            .chain(samples.iter().map(|s| s.name));
        assert_eq!(on_disk, checked.map(str::to_owned).collect());

        let [mut holds, mut writes] = [BTreeSet::new(), BTreeSet::new()];
        for sample in samples.into_iter().chain([golden]) {
            holds.extend(sample.holds);
            writes.extend(sample.writes);
        }
        let closed = closed();
        let (kinds, rest): (Vec<_>, Vec<_>) = (writes.difference(&holds)).partition(|key| {
            closed.iter().any(|root| root["title"] == key.owner) && key.tag.is_some()
        });
        assert!(
            kinds.is_empty(),
            "{kinds:?}: a new hello, reply, ask or answer kind bumps remote::VERSION"
        );
        assert!(
            rest.is_empty(),
            "{rest:?}: this build writes them and no sample holds them; append \
             one it writes to fuzz/seeds/remote and check it above"
        );
    }

    /// The roots whose kinds are closed within a version: a server ends the
    /// connection on a hello or ask it can't read (`serve::device`), and a
    /// device can't stream behind a reply it can't read nor match an answer it
    /// can't read to its ask; only `version_reply` tells either side to update.
    fn closed() -> [Value; 4] {
        [
            written::<Versioned<'static, Hello>>(),
            written::<Versioned<'static, Reply>>(),
            written::<Ask>(),
            written::<Answer>(),
        ]
    }

    /// The key `root`'s kinds ride on: the one property its variants fix.
    fn kind_key(root: &Value) -> String {
        let fixed: BTreeSet<&String> = (root["oneOf"].as_array().into_iter().flatten())
            .flat_map(|variant| variant["properties"].as_object().into_iter().flatten())
            .filter_map(|(name, field)| field.get("const").map(|_| name))
            .collect();
        let [key] = Vec::from_iter(fixed).try_into().expect("one kind key");
        key.clone()
    }

    /// The body of `recipe` in the workspace's justfile.
    fn recipe(recipe: &str) -> String {
        let justfile = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../justfile");
        let justfile = std::fs::read_to_string(justfile).expect("the justfile");
        let header = format!("\n{recipe}:\n");
        let at = justfile.find(&header).expect("the recipe") + header.len();
        let body = justfile[at..].lines();
        let body = body.take_while(|line| line.is_empty() || line.starts_with(' '));
        body.collect::<Vec<_>>().join("\n")
    }

    /// `just wire-frozen`'s freeze names `GOLDEN` and `SAMPLES`, which the
    /// sample test reads, and its `kind()` reads every [`closed`] root's kind;
    /// otherwise a break would pass it unseen.
    #[test]
    fn wire_frozen_freezes_these_samples_and_reads_every_closed_kind() {
        let gate = recipe("wire-frozen");
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let freeze = (gate.lines().map(str::trim_start))
            .find(|line| line.starts_with("git diff --exit-code"))
            .expect("wire-frozen's freeze");
        let names = |path: &str| {
            let path = Path::new(path).canonicalize().expect(path);
            let named = |word: &str| root.join(word).canonicalize().is_ok_and(|p| p == path);
            freeze.split_whitespace().any(named)
        };
        assert!(names(golden_path!()), "wire-frozen doesn't freeze GOLDEN");
        assert!(names(SAMPLES), "wire-frozen doesn't freeze SAMPLES");
        let kind = (gate.lines().map(str::trim_start))
            .find(|line| line.starts_with("kind()"))
            .expect("wire-frozen's kind()");
        for schema in closed() {
            let key = kind_key(&schema);
            assert!(kind.contains(&format!("\"{key}\"")), "kind() misses {key}");
        }
    }

    #[test]
    fn nothing_but_the_allowlist_reaches_the_wire() {
        let mut scene = full_scene();
        let id = AgentId::from_parts("claude-code", "lead");
        let lead = scene.agents.get_mut(&id).unwrap();
        lead.label = SlotLabel::renamed("/Users/someone/work/renamed-from-a-title");
        lead.pid = Some(crate::source::PidIdentity {
            pid: 919_191,
            started: None,
        });
        let local_model = std::env::temp_dir()
            .join("someone")
            .join("local-model.gguf");
        lead.model = Some(Arc::from(local_model.to_str().unwrap()));
        let line = sent(&scene);
        assert!(line.contains("\"model\":\"local-model.gguf\""), "{line}");
        for private in [
            "/Users",
            "someone",
            "session-of",
            "toolu_1",
            "secret.rs",
            "rm -rf",
            "renamed-from",
            "919191",
            "4242",
            "run-1",
        ] {
            assert!(!line.contains(private), "{private} left: {line}");
        }
    }

    /// `crowd` runs oldest first, against the id order the wire is in.
    #[test]
    fn desks_follow_the_devices_layout_not_the_servers() {
        let mut scene = crowd(&["c", "b", "a"]);
        for (i, slot) in scene.agents.values_mut().enumerate() {
            slot.desk = Some(FloorDesk::new(3, 9 + i));
        }
        let mut office = RemoteOffice::new([2, 2, 0, 0, 0, 0, 0, 0, 0, 0]);
        received(&mut office, &scene, AT);
        assert_eq!(desk_of(&office, "c"), Some(FloorDesk::new(0, 0)));
        assert_eq!(desk_of(&office, "b"), Some(FloorDesk::new(0, 1)));
        assert_eq!(desk_of(&office, "a"), Some(FloorDesk::new(1, 0)));
    }

    #[test]
    fn a_desk_outlives_its_neighbours_and_a_leavers_desk_is_reused() {
        let mut office = RemoteOffice::new(caps(4));
        received(&mut office, &crowd(&["a", "b", "c"]), AT);
        received(&mut office, &crowd(&["b", "c"]), AT);
        assert_eq!(desk_of(&office, "b"), Some(FloorDesk::new(0, 1)));
        assert_eq!(office.scene().agents.len(), 2);
        received(&mut office, &crowd(&["b", "c", "d"]), AT);
        assert_eq!(desk_of(&office, "d"), Some(FloorDesk::new(0, 0)));
    }

    /// One past the device's desks is kept unseated, with no arrival until a
    /// line frees it a desk, and walks in from that line.
    #[test]
    fn an_agent_past_the_devices_desks_is_unseated_until_one_frees() {
        let mut office = RemoteOffice::new(ONE_DESK);
        received(&mut office, &crowd(&["b"]), AT);
        received(&mut office, &crowd(&["b", "a"]), AT);
        assert_eq!(desk_of(&office, "b"), Some(FloorDesk::new(0, 0)));
        let a = slot_of(&office, "a").expect("kept");
        assert_eq!((a.desk, a.arrived_at), (None, None), "unseated");
        let freed = AT + 10_000;
        received(&mut office, &crowd(&["a"]), freed);
        let a = slot_of(&office, "a").expect("held");
        assert_eq!(a.desk, Some(FloorDesk::new(0, 0)));
        assert_eq!(a.arrived_at, Some(at(freed)));
    }

    #[test]
    fn one_never_seen_alive_takes_no_desk_to_leave_it() {
        let mut office = RemoteOffice::new(ONE_DESK);
        received(&mut office, &crowd(&["a", "b"]), AT);

        let mut scene = crowd(&["b", "c"]);
        let leaving = AgentId::from_parts("claude-code", "c");
        scene.agents.get_mut(&leaving).unwrap().exiting_at = Some(at(AT));
        received(&mut office, &scene, AT);

        assert!(slot_of(&office, "c").is_none());
        assert_eq!(desk_of(&office, "b"), Some(FloorDesk::new(0, 0)));
    }

    /// A smaller layout keeps whoever it can't seat, and a larger one
    /// seats them with no new line, everyone it fit at the desk they had.
    #[test]
    fn a_new_layout_keeps_whoever_it_cant_seat_until_it_can() {
        let mut office = RemoteOffice::new(ground_floor(3));
        received(&mut office, &crowd(&["c", "b", "a"]), AT);

        office.set_capacities(ONE_DESK, at(AT));
        assert_eq!(office.scene().floor_capacities(), &ONE_DESK);
        let desks = |office: &RemoteOffice| ["c", "b", "a"].map(|name| desk_of(office, name));
        assert_eq!(desks(&office), [Some(FloorDesk::new(0, 0)), None, None]);

        office.set_capacities([1, 2, 0, 0, 0, 0, 0, 0, 0, 0], at(AT));
        assert_eq!(
            desks(&office),
            [
                Some(FloorDesk::new(0, 0)),
                Some(FloorDesk::new(1, 0)),
                Some(FloorDesk::new(1, 1))
            ]
        );
    }

    /// `name`'s slot in `office`, if it holds one.
    fn slot_of<'a>(office: &'a RemoteOffice, name: &str) -> Option<&'a AgentSlot> {
        office
            .scene()
            .agents
            .get(&AgentId::from_parts("claude-code", name))
    }

    /// `scene` as `machine` writes it at `device_now`, received then.
    fn received_from(
        office: &mut RemoteOffice,
        scene: &SceneState,
        machine: &Machine,
        device_now: u64,
    ) {
        let line = encode(scene, machine, at(device_now)).expect("a scene encodes");
        office
            .apply(line.as_bytes(), at(device_now))
            .expect("it applies");
    }

    /// The first line after launch walks no one in, however fresh: the cast was
    /// in the room before the device opened it.
    #[test]
    fn the_first_line_walks_no_one_in() {
        let mut office = RemoteOffice::new(caps(4));
        received(&mut office, &crowd(&["a"]), AT);
        assert_eq!(slot_of(&office, "a").expect("seated").arrived_at, None);
    }

    /// A line from the same machine keeps a held slot's arrival, through a
    /// clock step that moves its other times, and walks one it hasn't held in
    /// from when its server made it: a reconnect walks no one in again.
    #[test]
    fn a_same_machine_line_keeps_a_held_slots_arrival() {
        let mut office = RemoteOffice::new(caps(4));
        received(&mut office, &crowd(&["a"]), AT);
        received(&mut office, &crowd(&["a", "b"]), AT);
        let b = slot_of(&office, "b").expect("seated");
        let arrived = b.arrived_at;
        assert_eq!(arrived, Some(b.created_at));

        let step = AT + 60_000;
        received(&mut office, &crowd(&["a", "b"]), step);
        let b = slot_of(&office, "b").expect("held");
        assert_ne!(
            Some(b.created_at),
            arrived,
            "premise: the step moved its times"
        );
        assert_eq!(b.arrived_at, arrived);
        assert_eq!(slot_of(&office, "a").expect("held").arrived_at, None);
    }

    /// The App's demo office, whose lines it applies as a server's.
    fn demo() -> Machine {
        Machine::new("demo", Os::Other)
    }

    /// A line from another machine walks the old cast out from the device's
    /// now, held until the exit grace window ends, and walks the new cast in
    /// from that same now, at the desks the old cast lends it: a demo office
    /// handing over to a live one.
    #[test]
    fn a_machine_change_walks_the_old_cast_out_and_the_new_one_in() {
        let demo = demo();
        let mut office = RemoteOffice::new(ground_floor(2));
        received_from(&mut office, &crowd(&["a", "b"]), &demo, AT);
        let switch = AT + 10_000;
        received_from(&mut office, &crowd(&["c", "d"]), &machine(), switch);
        for name in ["a", "b"] {
            let slot = slot_of(&office, name).expect("walking out");
            assert_eq!(slot.exiting_at, Some(at(switch)), "{name}");
        }
        for name in ["c", "d"] {
            let slot = slot_of(&office, name).expect("walking in");
            assert_eq!(slot.arrived_at, Some(at(switch)), "{name}");
        }
        let grace = u64::try_from(crate::state::reducer::EXIT_GRACE_WINDOW.as_millis())
            .expect("a grace window in ms");
        received_from(&mut office, &crowd(&["c", "d"]), &machine(), switch + grace);
        assert!(slot_of(&office, "a").is_some(), "held through the window");
        received_from(
            &mut office,
            &crowd(&["c", "d"]),
            &machine(),
            switch + grace + 1,
        );
        assert!(
            slot_of(&office, "a").is_none() && slot_of(&office, "b").is_none(),
            "gone once the window ends"
        );
        assert_eq!(
            slot_of(&office, "c").expect("held").arrived_at,
            Some(at(switch))
        );
    }

    /// A cast back from another machine within its grace is in the room again,
    /// so a line from its own machine that drops it drops it at once.
    #[test]
    fn a_cast_back_within_its_grace_leaves_as_any_other() {
        let mut office = RemoteOffice::new(caps(4));
        received_from(&mut office, &crowd(&["a"]), &demo(), AT);
        received_from(&mut office, &crowd(&["c"]), &machine(), AT + 1_000);
        received_from(&mut office, &crowd(&["a"]), &demo(), AT + 2_000);
        let back = slot_of(&office, "a").expect("back");
        assert_eq!(back.exiting_at, None, "premise: in the room again");
        received_from(&mut office, &crowd(&[]), &demo(), AT + 3_000);
        assert!(slot_of(&office, "a").is_none());
    }

    /// A slot walking out lends its desk once its server stops naming it; named
    /// again before its walk ends, it never shares that desk with the staying
    /// agent who took it.
    #[test]
    fn a_lender_named_again_never_shares_its_lent_desk() {
        let staying_at = |office: &RemoteOffice, desk| {
            (office.scene().agents.values())
                .filter(|slot| slot.exiting_at.is_none() && slot.desk == Some(desk))
                .count()
        };
        let desk = FloorDesk::new(0, 0);
        let mut office = RemoteOffice::new(ONE_DESK);
        received(&mut office, &crowd(&["x"]), AT);
        let mut leaving = crowd(&["x", "y"]);
        let x = AgentId::from_parts("claude-code", "x");
        leaving.agents.get_mut(&x).unwrap().exiting_at = Some(at(AT));
        received(&mut office, &leaving, AT);
        received(&mut office, &crowd(&["y"]), AT + 1_000);
        assert!(
            slot_of(&office, "x").is_some(),
            "premise: still walking out"
        );
        assert_eq!(desk_of(&office, "y"), Some(desk), "premise: lent");

        received(&mut office, &crowd(&["x", "y"]), AT + 2_000);
        assert_eq!(slot_of(&office, "x").expect("back").exiting_at, None);
        assert_eq!(staying_at(&office, desk), 1);

        let mut office = RemoteOffice::new(ONE_DESK);
        received_from(&mut office, &crowd(&["a"]), &demo(), AT);
        received_from(&mut office, &crowd(&["c"]), &machine(), AT + 1_000);
        received_from(&mut office, &crowd(&["a"]), &demo(), AT + 2_000);
        assert_eq!(staying_at(&office, desk), 1, "a machine switched back");
    }

    /// A slot its server still names keeps its desk while it walks out: the
    /// server can still take it back in place (`fsm::resurrect_in_place`).
    #[test]
    fn a_slot_its_server_still_names_keeps_its_desk_while_it_walks_out() {
        let mut office = RemoteOffice::new(ONE_DESK);
        received(&mut office, &crowd(&["x"]), AT);
        let mut scene = crowd(&["x", "y"]);
        let leaving = AgentId::from_parts("claude-code", "x");
        scene.agents.get_mut(&leaving).unwrap().exiting_at = Some(at(AT));
        received(&mut office, &scene, AT);
        assert!(slot_of(&office, "x").is_some_and(|x| x.exiting_at.is_some()));
        assert_eq!(desk_of(&office, "x"), Some(FloorDesk::new(0, 0)));
        assert_eq!(desk_of(&office, "y"), None);
    }

    /// A desk a new layout frees goes to one staying, never to one walking
    /// out, which seated would appear partway through its exit.
    #[test]
    fn a_new_layout_seats_one_staying_and_never_one_walking_out() {
        let mut office = RemoteOffice::new(ground_floor(2));
        received_from(&mut office, &crowd(&["a", "b"]), &demo(), AT);
        received_from(&mut office, &crowd(&["c", "d"]), &machine(), AT + 1_000);
        office.set_capacities(ONE_DESK, at(AT + 1_000));
        office.set_capacities(ground_floor(3), at(AT + 1_000));
        assert_eq!(desk_of(&office, "d"), Some(FloorDesk::new(0, 1)));
        assert_eq!(desk_of(&office, "b"), None);
    }

    /// A new layout seats as a line does: one the last line no longer names
    /// lends its desk, so the staying agent a shrink displaces takes it at once.
    #[test]
    fn a_new_layout_lends_the_desk_of_one_no_line_names() {
        let x = AgentId::from_parts("claude-code", "x");
        let mut office = RemoteOffice::new(ground_floor(2));
        let mut cast = crowd(&["x", "y"]);
        received(&mut office, &cast, AT);
        cast.agents.get_mut(&x).expect("x").exiting_at = Some(at(AT));
        received(&mut office, &cast, AT + 500);
        cast.agents.remove(&x);
        received(&mut office, &cast, AT + 1_000);
        assert_eq!(
            (desk_of(&office, "x"), desk_of(&office, "y")),
            (Some(FloorDesk::new(0, 0)), Some(FloorDesk::new(0, 1))),
            "premise: the unnamed leaver still sits at the ground desk"
        );
        office.set_capacities(ONE_DESK, at(AT + 1_000));
        assert_eq!(desk_of(&office, "y"), Some(FloorDesk::new(0, 0)));
    }

    #[test]
    fn a_clock_off_the_servers_shifts_every_time_by_the_skew() {
        for skew in [5_000, -5_000_i64] {
            let shifted = |ms: u64| at(ms.saturating_add_signed(skew));
            let now = AT.saturating_add_signed(skew);
            let child_id = AgentId::from_parts("claude-code", "child");
            let mut alive = full_scene();
            alive.agents.get_mut(&child_id).unwrap().exiting_at = None;
            let mut office = RemoteOffice::new(caps(4));
            received(&mut office, &alive, now);
            received(&mut office, &full_scene(), now);
            let scene = office.scene();
            let lead = &scene.agents[&AgentId::from_parts("claude-code", "lead")];
            assert_eq!(lead.state_started_at, shifted(AT - 2_000));
            assert_eq!(lead.created_at, shifted(AT - 60_000));
            assert_eq!(lead.last_usage.unwrap().seen_at, shifted(AT - 700));
            assert_eq!(lead.effort.as_ref().unwrap().seen_at, shifted(AT - 500));
            assert_eq!(scene.agents[&child_id].exiting_at, Some(shifted(AT - 100)));
            let (_, _, gateway) = scene.daemons().next().unwrap();
            assert_eq!(gateway.entered_at, shifted(AT - 90_000));
            assert_eq!(gateway.last_seen, shifted(AT - 300));
        }
    }

    #[test]
    fn jitter_leaves_an_agents_times_alone_and_a_clock_step_does_not() {
        let scene = full_scene();
        let id = AgentId::from_parts("claude-code", "lead");
        let drift = MAX_CLOCK_DRIFT.as_millis() as u64;
        for (inside, outside) in [(AT + drift, AT + drift + 1), (AT - drift, AT - drift - 1)] {
            let mut office = RemoteOffice::new(caps(4));
            received(&mut office, &scene, AT);
            let first = office.scene().agents[&id].state_started_at;

            received(&mut office, &scene, inside);
            assert_eq!(office.scene().agents[&id].state_started_at, first);

            received(&mut office, &scene, outside);
            assert_ne!(office.scene().agents[&id].state_started_at, first);
        }
    }

    #[test]
    fn a_running_gateway_is_still_running_on_the_device() {
        let mut office = RemoteOffice::new(caps(4));
        received(&mut office, &full_scene(), AT);
        let (source, instance, gateway) = office.scene().daemons().next().unwrap();
        assert_eq!((source, instance.as_str()), ("openclaw", "18789"));
        assert_eq!(gateway.display_state(), DaemonState::Running);
        assert_eq!(gateway.active_sessions, 2);
    }

    #[test]
    fn every_daemon_state_survives_the_wire() {
        for (liveness, turns, state) in [
            (DaemonLiveness::UP, 0, DaemonState::Idle),
            (DaemonLiveness::UP, 1, DaemonState::Running),
            (
                DaemonLiveness::Up { degraded: true },
                0,
                DaemonState::Degraded,
            ),
            (DaemonLiveness::Down, 0, DaemonState::Down),
        ] {
            let mut scene = SceneState::uniform(1);
            scene.insert_daemon(
                "openclaw",
                DaemonInstanceId::new("1").expect("not blank"),
                DaemonPresence {
                    liveness,
                    active_sessions: 0,
                    last_seen: at(AT),
                    entered_at: at(AT),
                    in_flight_turns: (0..turns).map(|n| (TurnKey::Seq(n), at(AT))).collect(),
                    current_pid: None,
                },
            );
            let mut office = RemoteOffice::new(caps(1));
            received(&mut office, &scene, AT);
            let (_, _, got) = office.scene().daemons().next().unwrap();
            assert_eq!(got.display_state(), state);
        }
    }

    #[test]
    fn a_blank_gateway_id_drops_only_that_gateway() {
        let mut line: Value = serde_json::from_str(GOLDEN).unwrap();
        let mut blank = line["daemons"][0].clone();
        blank["instance"] = " ".into();
        line["daemons"].as_array_mut().unwrap().insert(0, blank);
        let line = line.to_string();

        let mut office = RemoteOffice::new(caps(4));
        office.apply(line.as_bytes(), at(AT)).expect("it applies");

        let daemons: Vec<_> = (office.scene().daemons())
            .map(|(_, instance, _)| instance.as_str())
            .collect();
        assert_eq!(daemons, ["18789", "18790", "18791", "18792"]);
    }

    #[test]
    fn a_gateway_that_left_the_line_leaves_the_office() {
        let mut office = RemoteOffice::new(caps(4));
        received(&mut office, &full_scene(), AT);
        received(&mut office, &crowd(&[]), AT);
        assert_eq!(office.scene().daemons().count(), 0);
    }

    #[test]
    fn what_a_newer_server_adds_is_read_as_the_nearest_known_thing() {
        let line = format!(
            "{{\"v\":{VERSION},\"now_ms\":{AT},\"new_field\":1,\
             \"machine\":{{\"name\":\"st\\u202eudio\\n\",\"os\":{{\"kind\":\"plan9\"}},\"new_field\":1}},\
             \"agents\":[\
             {{\"id\":7,\"source\":\"a-new-cli\",\"activity\":{{\"state\":\"thinking\"}},\
             \"state_since_ms\":{AT},\"created_ms\":{AT},\"tool_calls\":0,\"running_ms\":0,\
             \"tokens\":0,\"new_field\":true}},\
             {{\"id\":8,\"source\":\"a-new-cli\",\
             \"activity\":{{\"state\":\"running\",\"tool\":{{\"kind\":\"a-new-tool\"}}}},\
             \"state_since_ms\":{AT},\"created_ms\":{AT},\"tool_calls\":0,\"running_ms\":0,\
             \"tokens\":0}}],\
             \"daemons\":[{{\"source\":\"openclaw\",\"instance\":\"1\",\
             \"activity\":{{\"state\":\"napping\"}},\"active_sessions\":0,\
             \"entered_ms\":{AT},\"last_seen_ms\":{AT}}}]}}\n"
        );
        let mut office = RemoteOffice::new(caps(4));
        office.apply(line.as_bytes(), at(AT)).expect("it applies");
        assert_eq!(office.machine(), Some(&Machine::new("studio", Os::Other)));
        let agents: Vec<_> = office.scene().agents.values().collect();
        assert_eq!(agents.len(), 2);
        assert_eq!(agents[0].state, ActivityState::Idle);
        assert!(matches!(
            agents[1].state,
            ActivityState::Running {
                item: Some(ToolUse {
                    kind: ToolKind::Other,
                    ..
                })
            }
        ));
        let (_, _, gateway) = office.scene().daemons().next().unwrap();
        assert_eq!(gateway.display_state(), DaemonState::Idle);
    }

    #[test]
    fn another_version_is_refused_by_name_and_leaves_the_office_alone() {
        let mut office = RemoteOffice::new(caps(4));
        received(&mut office, &crowd(&["a"]), AT);
        let line = format!("{{\"v\":{},\"changed\":\"everything\"}}\n", VERSION + 1);
        let err = office.apply(line.as_bytes(), at(AT)).unwrap_err();
        assert!(matches!(err, WireError::Incompatible { v } if v == VERSION + 1));
        assert_eq!(office.scene().agents.len(), 1);
    }

    #[test]
    fn a_broken_line_is_an_error_and_leaves_the_office_alone() {
        let mut office = RemoteOffice::new(caps(4));
        received(&mut office, &crowd(&["a"]), AT);
        for line in ["", "not json", &format!("{{\"v\":{VERSION}}}")] {
            let err = office.apply(line.as_bytes(), at(AT)).unwrap_err();
            assert!(matches!(err, WireError::Malformed(_)), "{line:?}");
        }
        assert_eq!(office.scene().agents.len(), 1);
    }

    #[test]
    fn a_hello_and_a_reply_survive_their_line() {
        for hello in [
            Hello::pair("c", DEVICE),
            Hello::Resume { token: "t".into() },
        ] {
            let line = hello.line().expect("it encodes");
            assert_eq!(
                Hello::from_line(line.as_bytes()).expect("it decodes"),
                hello
            );
        }
        for reply in [
            Reply::Paired { token: "t".into() },
            Reply::Resumed,
            Reply::Refused,
        ] {
            let line = reply.line().expect("it encodes");
            assert_eq!(
                Reply::from_line(line.as_bytes()).expect("it decodes"),
                reply
            );
        }
    }

    /// Whatever else a hello or reply of another version holds, its `v` is all
    /// that is read: a mismatch is never a refusal, nor a hello that spends a code.
    #[test]
    fn a_peer_of_another_version_is_named_before_the_rest_is_read() {
        for v in [0, VERSION + 1] {
            let incompatible = |read: Result<(), WireError>| matches!(read, Err(WireError::Incompatible { v: named }) if named == v);
            let hello = format!("{{\"v\":{v},\"hello\":\"pair\",\"code\":\"c\"}}\n");
            assert!(incompatible(Hello::from_line(hello.as_bytes()).map(drop)));
            for reply in [
                format!("{{\"v\":{v}}}"),
                format!("{{\"v\":{v},\"reply\":\"refused\"}}"),
                format!("{{\"v\":{v},\"a-shape\":[\"to come\"]}}"),
            ] {
                let read = Reply::from_line(reply.as_bytes()).map(drop);
                assert!(incompatible(read), "{reply}");
            }
        }
    }

    #[test]
    fn a_hello_or_reply_without_its_version_is_malformed() {
        let malformed = |read: Result<(), WireError>| matches!(read, Err(WireError::Malformed(_)));
        for line in [
            r#"{"hello":"pair","code":"c"}"#,
            r#"{"v":"1","hello":"pair","code":"c"}"#,
            "not json",
        ] {
            assert!(
                malformed(Hello::from_line(line.as_bytes()).map(drop)),
                "{line}"
            );
        }
        for line in [r#"{"reply":"refused"}"#, r#"{"v":-1,"reply":"refused"}"#] {
            assert!(
                malformed(Reply::from_line(line.as_bytes()).map(drop)),
                "{line}"
            );
        }
    }

    /// A pair hello names its device, which a server keeps beside its token.
    #[test]
    fn a_pair_hello_without_its_name_is_malformed() {
        let line = format!(r#"{{"v":{VERSION},"hello":"pair","code":"c"}}"#);
        let read = Hello::from_line(line.as_bytes());
        assert!(matches!(read, Err(WireError::Malformed(_))), "{read:?}");
    }

    /// A device's name is a stranger's, read as a machine's is.
    #[test]
    fn a_devices_name_reads_display_safe() {
        let dirty = format!(
            "x\u{1b}[2J\u{202e}{}",
            "y".repeat(MAX_DECODED_FIELD_CHARS * 2)
        );
        let line = serde_json::json!({"v": VERSION, "hello": "pair", "code": "c", "name": dirty});
        let read = Hello::from_line(line.to_string().as_bytes());
        let Ok(Hello::Pair { name, .. }) = read else {
            panic!("a pair hello: {read:?}");
        };
        assert!(!name.contains(['\u{1b}', '\u{202e}']), "{name}");
        assert!(
            name.chars().count() <= MAX_DECODED_FIELD_CHARS + 1,
            "{name}"
        );
    }

    /// What a device sends of a name is safe to display, as a machine's is.
    #[test]
    fn a_pair_hellos_name_is_made_display_safe() {
        let Hello::Pair { name, .. } = Hello::pair("c", "x\u{1b}\u{202e}y") else {
            panic!("a pair hello");
        };
        assert_eq!(name, "xy");
    }

    /// The longest pair line a device writes, a [`PairLink`]'s code beside a
    /// name past the cap in the widest characters or the widest escapes, fits
    /// [`MAX_LINE_BYTES`] and keeps as much of the name as fits.
    #[test]
    fn a_pair_hellos_name_is_cut_on_a_char_boundary_to_fit_its_line() {
        let code = "F".repeat(SECRET_BYTES * 2);
        for unit in ["\u{1F600}", "\""] {
            let name = unit.repeat(MAX_LINE_BYTES);
            let hello = Hello::pair(&code, &name);
            let line = hello.line().expect("it encodes");
            assert!(line.len() <= MAX_LINE_BYTES, "{line}");
            let Hello::Pair { name: kept, .. } = hello else {
                panic!("a pair hello");
            };
            assert!(!kept.is_empty() && name.starts_with(&kept), "{kept}");
            let longer = Hello::Pair {
                code: code.clone(),
                name: kept + unit,
            };
            let longer = longer.line().expect("it encodes");
            assert!(longer.len() > MAX_LINE_BYTES, "cut short: {line}");
        }
    }

    /// A device of another release times its stream by the values it was built
    /// with, so a version holds them as it holds its lines.
    #[test]
    fn the_stream_keeps_its_versions_timing() {
        assert_eq!(
            (VERSION, HEARTBEAT, SILENCE_LIMIT),
            (2, Duration::from_secs(15), Duration::from_secs(20)),
            "a change to HEARTBEAT or SILENCE_LIMIT bumps remote::VERSION"
        );
    }

    /// A server writes no reply kind a device of its version can't name, since
    /// a new one bumps VERSION: one is a broken line, which a device retries,
    /// never a refusal that sends it back to a QR.
    #[test]
    fn a_reply_kind_this_build_does_not_name_is_a_broken_line() {
        let line = format!(r#"{{"v":{VERSION},"reply":"from_the_future","extra":1}}"#);
        assert!(matches!(
            Reply::from_line(line.as_bytes()),
            Err(WireError::Malformed(_))
        ));
    }

    #[test]
    fn a_row_reads_back_through_its_accessors() {
        let row = SourceRow::new("kimi", "Kimi Code CLI", SourceState::Connected, true);
        assert_eq!(row.id(), "kimi");
        assert_eq!(row.display_name(), "Kimi Code CLI");
        assert_eq!(row.state(), SourceState::Connected);
        assert!(row.attention());
    }

    /// A new ask or answer kind bumps VERSION, so one this build can't name is
    /// no ask, which ends a server's connection, and no answer.
    #[test]
    fn an_ask_or_answer_kind_this_build_does_not_name_is_unreadable() {
        let ask = serde_json::from_str::<Ask>(r#"{"ask":"from_the_future","x":1}"#);
        assert!(ask.is_err(), "{ask:?}");
        assert_eq!(
            Answer::from_line(br#"{"answer":"from_the_future","x":1}"#),
            None
        );
    }

    /// A row's state is open within a version: a newer server's keeps its answer.
    #[test]
    fn a_newer_servers_source_state_is_read_as_unknown() {
        let line = br#"{"answer":"sources","rows":[{"id":"a","display_name":"A","state":{"kind":"from_the_future","x":1},"attention":false}]}"#;
        let Some(Answer::Sources { rows }) = Answer::from_line(line) else {
            panic!("an answer");
        };
        assert_eq!(rows[0].state(), SourceState::Unknown);
    }

    #[test]
    fn an_office_line_is_no_answer_and_an_answer_is_no_office_line() {
        assert_eq!(Answer::from_line(GOLDEN.as_bytes()), None);
        assert_eq!(Answer::from_line(sent(&full_scene()).as_bytes()), None);
        for broken in [&b""[..], b"not json", br#"{"answer":"sources"}"#] {
            assert_eq!(Answer::from_line(broken), None);
        }

        let mut office = RemoteOffice::new(caps(4));
        received(&mut office, &crowd(&["a"]), AT);
        let answer = serde_json::to_string(&Answer::Unsupported).unwrap();
        let err = office.apply(answer.as_bytes(), at(AT)).unwrap_err();
        assert!(matches!(err, WireError::Malformed(_)));
        assert_eq!(office.scene().agents.len(), 1);
    }

    #[test]
    fn a_hostile_row_is_bounded_and_stripped_where_it_enters() {
        let dirty = format!(
            "x\u{1b}[2J\u{202e}{}",
            "y".repeat(MAX_DECODED_FIELD_CHARS * 2)
        );
        let line = serde_json::json!({
            "answer": "sources",
            "rows": [{"id": dirty, "display_name": dirty, "state": {"kind": "connected"}, "attention": false}],
        })
        .to_string();
        let Some(Answer::Sources { rows }) = Answer::from_line(line.as_bytes()) else {
            panic!("an answer");
        };
        for text in [rows[0].id(), rows[0].display_name()] {
            assert!(!text.contains(['\u{1b}', '\u{202e}']), "{text}");
            assert!(
                text.chars().count() <= MAX_DECODED_FIELD_CHARS + 1,
                "{text}"
            );
        }
    }

    const EVERY_DIGIT: &str = "0123456789ABCDEF";

    fn link() -> PairLink {
        PairLink {
            host: "studio.local".into(),
            port: 47820,
            spki: EVERY_DIGIT.repeat(PIN_BYTES * 2 / EVERY_DIGIT.len()),
            code: EVERY_DIGIT.repeat(SECRET_BYTES * 2 / EVERY_DIGIT.len()),
            expires: UNIX_EPOCH + Duration::from_secs(AT / 1000),
        }
    }

    #[test]
    fn a_pair_link_survives_its_text() {
        for (port, secs) in [(1, 0), (47820, AT / 1000), (u16::MAX, u64::from(u32::MAX))] {
            let expires = UNIX_EPOCH + Duration::from_secs(secs);
            let link = PairLink {
                port,
                expires,
                ..link()
            };
            let text = link.to_string();
            assert!(text.starts_with(PAIR_LINK_PREFIX), "{text}");
            assert_eq!(text.parse::<PairLink>().expect("it parses"), link);
        }
    }

    /// A link can reach a device from anywhere a URL can, so nothing it carries
    /// is taken on trust.
    #[test]
    fn a_pair_link_refuses_what_a_server_never_writes() {
        let with = |key: &str, value: &str| {
            let mut fields = [
                (VERSION_KEY, VERSION.to_string()),
                (HOST, "studio.local".to_owned()),
                (PORT, "47820".to_owned()),
                (SPKI_KEY, link().spki),
                (EXPIRES, (AT / 1000).to_string()),
                (CODE, link().code),
            ];
            let field = fields.iter_mut().find(|(k, _)| *k == key).expect("a field");
            field.1 = value.to_owned();
            let fragment: Vec<_> = fields.iter().map(|(k, v)| format!("{k}={v}")).collect();
            format!("{PAIR_LINK_PREFIX}{}", fragment.join("&"))
        };
        // One character past each edge of the digits' ranges, at full length.
        let edges = ['/', ':', '@', 'G'].into_iter().flat_map(|edge| {
            let bad = |value: String| value.replacen('0', &edge.to_string(), 1);
            [
                with(SPKI_KEY, &bad(link().spki)),
                with(CODE, &bad(link().code)),
            ]
        });
        for bad in edges.chain([
            "https://pair?host=a".to_owned(),
            format!("{PAIR_LINK_PREFIX}host=a"),
            with(HOST, "studio.local").replacen('#', "?", 1),
            with(VERSION_KEY, ""),
            with(VERSION_KEY, "x"),
            with(VERSION_KEY, "01"),
            with(HOST, ""),
            with(HOST, "evil.example/path"),
            with(HOST, "a@b"),
            with(PORT, "0"),
            with(PORT, "70000"),
            with(SPKI_KEY, &"A".repeat(PIN_BYTES * 2 - 1)),
            with(SPKI_KEY, &"A".repeat(PIN_BYTES * 2 + 1)),
            with(SPKI_KEY, &"zz".repeat(PIN_BYTES)),
            with(SPKI_KEY, &"ab".repeat(PIN_BYTES)),
            with(CODE, ""),
            with(CODE, &"C".repeat(SECRET_BYTES * 2 - 1)),
            with(CODE, &"C".repeat(SECRET_BYTES * 2 + 1)),
            with(CODE, &"cd".repeat(SECRET_BYTES)),
            with(EXPIRES, ""),
            with(EXPIRES, "-1"),
            with(EXPIRES, "1.5"),
            with(EXPIRES, "01"),
            with(EXPIRES, &u64::MAX.to_string()),
            format!("{}&{PORT}=1", link()),
            format!("{}&extra=1", link()),
            link()
                .to_string()
                .replace("host=studio.local", "host=a&port=1&host=b"),
            link()
                .to_string()
                .replace(&format!("&{EXPIRES}={}", AT / 1000), ""),
        ]) {
            assert!(bad.parse::<PairLink>().is_err(), "{bad}");
        }
    }
}
