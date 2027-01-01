use std::borrow::Cow;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::id::AgentId;
use crate::state::{ToolKind, TurnKey};

/// The transcript watcher's poll backstop, and the cadence profile rescans
/// ride. Ungated, because it also bounds how far a transcript lags its write
/// for the state layer. On Windows, a seen transcript its writer holds open
/// is looked at sooner, every `jsonl::HELD_OPEN_INTERVAL`.
#[doc(hidden)]
pub const DEFAULT_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60);

/// Which transport produced an event. The reducer reads it for:
///
/// - a session's lifecycle: what may create, end or revive it
///   (`Reducer::authorizes`), and only a hook's `Identity` registers one;
/// - whether an event counts as live work or as a replay;
/// - whether an agent's hooks are heard, which alone can end some sources' turns;
/// - which pending call a request binds by deduction: one seen on the
///   transport that raised it;
/// - which start answers a request that names nothing and holds on no call: one
///   on the transport that raised it, its call's first there or one naming no
///   call;
/// - which open calls a new reply ends: those a transcript has named.
///
/// A call's facts merge on its record whatever transport carries them. Lives
/// on the source side because every `Source` implementor must tag its own
/// events; the reducer is downstream.
///
/// `#[non_exhaustive]`: keeps adding a transport a non-breaking change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Transport {
    /// Arrived over the hook socket/named pipe — live.
    Hook,
    /// Read from a transcript JSONL file (may be a historical replay).
    Jsonl,
}

/// What a tool call runs, each part its own field, so a reader takes the tool,
/// the target or the kind and never scans the text a row shows.
///
/// `#[non_exhaustive]`: keeps adding a tool category non-breaking.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum ToolDetail {
    /// A subagent dispatch: the parent shows Delegating until its
    /// `ToolUseEnd`.
    Task,
    /// Any other tool.
    Generic {
        /// The tool's name, as its CLI spells it; a placeholder where the line names
        /// none.
        tool: Arc<str>,
        /// What this call is on: a command, a file's name, a pattern.
        target: Option<Arc<str>>,
        /// The kind of work it does, by its CLI's own names.
        kind: ToolKind,
    },
}

impl ToolDetail {
    /// The tool's name; a delegation's reads `Delegating`.
    pub fn tool(&self) -> &str {
        match self {
            ToolDetail::Task => "Delegating",
            ToolDetail::Generic { tool, .. } => tool,
        }
    }
    /// What the call is on, when its CLI says.
    pub fn target(&self) -> Option<&str> {
        match self {
            ToolDetail::Task => None,
            ToolDetail::Generic { target, .. } => target.as_deref(),
        }
    }
    /// The kind of work the desk shows. A tool that merely spells `Delegating`
    /// is no [`ToolKind::Task`], whose stale window only a dispatch gets.
    pub fn kind(&self) -> ToolKind {
        match self {
            ToolDetail::Task => ToolKind::Task,
            ToolDetail::Generic { kind, .. } => *kind,
        }
    }
    /// One row's text: the tool, and `: target` after it.
    pub fn display(&self) -> Cow<'_, str> {
        match self.target() {
            Some(target) => format!("{}: {target}", self.tool()).into(),
            None => self.tool().into(),
        }
    }
    /// The detail of a call of `tool`, a tool of `kind`, on `target`.
    pub(crate) fn of(kind: ToolKind, tool: &str, target: Option<&str>) -> Self {
        match kind {
            ToolKind::Task => ToolDetail::Task,
            kind => ToolDetail::Generic {
                tool: tool.into(),
                target: target.map(Into::into),
                kind,
            },
        }
    }
    /// Parses a `Generic`'s [`Self::display`] text, for a scripted scene and a
    /// test, `source` saying the kind of its own tools. A tool whose every call
    /// dispatches a subagent gives a `Task`, whose own text, `Delegating`, doesn't
    /// parse back.
    pub fn from_display(source: &str, text: &str) -> Self {
        let (tool, target) = text
            .split_once(": ")
            .map_or((text, None), |(t, on)| (t, Some(on)));
        Self::of(decoder::tool_kind(source, tool), tool, target)
    }
    /// Whether this is the `Task` delegation category.
    pub fn is_task(&self) -> bool {
        self.kind() == ToolKind::Task
    }
}

/// [`ToolDetail::from_display`] for a Claude Code call.
impl From<&str> for ToolDetail {
    fn from(text: &str) -> Self {
        Self::from_display(claude_code::SOURCE_NAME, text)
    }
}

/// The event vocabulary every source decodes into.
///
/// `#[non_exhaustive]`: keeps adding a variant non-breaking.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum AgentEvent {
    /// A session began — registers a new agent slot, seated at the first free desk or unseated.
    SessionStart {
        /// The new session's agent id.
        agent_id: AgentId,
        /// The originating CLI (registry source name, e.g. `"claude-code"`).
        source: String,
        /// The CLI's own session identifier.
        session_id: String,
        /// The session's working directory (drives the desk label + team outfit).
        cwd: PathBuf,
        /// The parent agent when this is a subagent, else `None`.
        parent_id: Option<AgentId>,
    },
    /// A tool call started — the slot goes Running.
    #[non_exhaustive]
    ToolUseStart {
        /// The acting agent.
        agent_id: AgentId,
        /// The tool call's id, which pairs it with its `ToolUseEnd`.
        tool_use_id: Option<String>,
        /// Structured tool detail (e.g. a subagent-dispatch `Task`), when known.
        detail: Option<ToolDetail>,
        /// Its id across its source's transcripts, where its wire names one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        copy_id: Option<CopyId>,
    },
    /// A tool call finished, or a wait keyed on a question's own id ended.
    ToolUseEnd {
        /// The acting agent.
        agent_id: AgentId,
        /// The id that ended: the call's, or the question's.
        tool_use_id: Option<String>,
    },
    /// A line of one of the model's replies. Only a CLI that sends the model a
    /// first result for each call of one reply before the model writes the next
    /// (Claude's API requires it:
    /// <https://platform.claude.com/docs/en/agents-and-tools/tool-use/handle-tool-calls>)
    /// gives one, since the first line of a reply ends the calls its transcript
    /// named before it: a call whose CLI died under it has no end of its own.
    Reply {
        /// The agent replying.
        agent_id: AgentId,
        /// The reply's id, which each of its lines repeats.
        reply_id: String,
    },
    /// A call about to run, named by its tool: a pending call a request can
    /// bind by that name, with no item of its own (codex's `PreToolUse`; CC's
    /// and kimi's beside their start).
    ToolUsePending {
        /// The acting agent.
        agent_id: AgentId,
        /// The call's id.
        tool_use_id: String,
        /// The tool's wire name, the key a request names it by; `None` when
        /// the wire carries none, which binds by no name.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool_name: Option<String>,
        /// The turn the wire names, which can be over: a codex cell's call names
        /// the one that started the cell.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turn: Option<TurnKey>,
        /// The call that runs this one, whose end ends it too.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_tool_use_id: Option<String>,
    },
    /// A turn started.
    TurnStart {
        /// The agent whose turn started.
        agent_id: AgentId,
        /// The turn.
        turn: TurnKey,
        /// When the line that says so was written; `None` where it names no time,
        /// or from a source whose turns need none. One whose turns end on another
        /// transport does: a turn written before that transport was first heard
        /// from the agent, or with no time, doesn't open.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at: Option<SystemTime>,
    },
    /// A hook blocked an end of the agent's turn and sent the agent on in it,
    /// whether that [`TurnEnd`](Self::TurnEnd) comes before this or after.
    TurnSentOn {
        /// The agent sent on.
        agent_id: AgentId,
        /// The turn that goes on.
        turn: TurnKey,
        /// When the line that says so was written, which also names it: read
        /// again, it tells of the same time.
        at: SystemTime,
    },
    /// The agent's foreground work ended: its turn, or a wait outside one
    /// (codewhale `session_idle`). It names no call.
    TurnEnd {
        /// The agent whose work ended.
        agent_id: AgentId,
        /// The turn; `None` from a source whose turn end names none.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turn: Option<TurnKey>,
    },
    /// The turn a hook says its agent is in, which can arrive before the
    /// watcher reads its transcript's earlier lines (codex's
    /// `UserPromptSubmit`): it opens, closes and supersedes no turn.
    TurnNamed {
        /// The agent the hook names the turn of.
        agent_id: AgentId,
        /// The turn.
        turn: TurnKey,
    },
    /// An agent is blocked on a permission/input prompt: the one its [`Asker`] says
    /// goes RequiresAction, unless its CLI's own reviewer decides (`reviewer_may_decide`).
    ///
    /// `#[non_exhaustive]`: keeps adding a field non-breaking
    /// ([Cargo's SemVer guide](https://doc.rust-lang.org/1.100.0/cargo/reference/semver.html#enum-fields-new)).
    #[non_exhaustive]
    UserActionRequest {
        /// The agent the wire names, which may not be the one that asks (`asker`).
        agent_id: AgentId,
        /// Why it requires action, in the wire's words or the decoder's own;
        /// `None` where neither gives any.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        /// The id whose end answers it: the gated call's, when the wire names
        /// one (omp `tool_approval_requested`, kimi `tool_call_id`), or the
        /// question's own, when its answer names that (opencode
        /// `permission.asked`, dsh `approval_asked`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool_use_id: Option<String>,
        /// The gated tool's wire name, when the wire names one: a request
        /// naming no call holds that tool's pending calls.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool_name: Option<String>,
        /// The turn the wire names, which can be over, as
        /// [`ToolUsePending`](Self::ToolUsePending)'s can.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turn: Option<TurnKey>,
        /// Which of its call's waits this is, where one call can wait more than
        /// once: a request under an id its call never met waits again, and one
        /// under an id it met is a replay (omp `tool_approval_requested`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
        /// The call that dispatched the gated one (omp's eval-dispatched
        /// calls), or that a question under its own id is about, when the wire
        /// names it: its end answers the request too.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_tool_use_id: Option<String>,
        /// The wire leaves open whether the user or the CLI's own reviewer
        /// decides: a [`Resolution::Reviewer`] of its turn says the reviewer
        /// does (codex's `PermissionRequest`).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        reviewer_may_decide: bool,
        /// An elicitation whose wire gives it no id (Claude Code's and grok's
        /// `elicitation_dialog`): another prompt's answer is not its answer, since
        /// one dialog can wait behind the other
        /// (<https://code.claude.com/docs/en/hooks#notification>).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        elicitation: bool,
        /// Who asks, where that may not be `agent_id`.
        #[serde(default, skip_serializing_if = "Asker::is_named")]
        asker: Asker,
    },
    /// A signal that answers those of the agent's standing requests its
    /// [`Resolution`] says; a [`Resolution::Reviewer`] answers its turn's later
    /// approvals too. It ends no item.
    UserActionResolved {
        /// The agent whose requests this answers.
        agent_id: AgentId,
        /// What answered it.
        by: Resolution,
    },
    /// Late-discovered display name (e.g. CC subagent `attributionAgent`).
    /// Reducer overrides the slot label; noop if the slot doesn't exist.
    Rename {
        /// The agent to relabel.
        agent_id: AgentId,
        /// The new display label.
        label: String,
    },
    /// The name a transcript, or else its path, last gave its session, for a slot
    /// nothing has named since: a rename's name is never replaced, and an absent
    /// slot stays absent.
    LabelHint {
        /// The agent the label names.
        agent_id: AgentId,
        /// The name.
        label: String,
    },
    /// The folder a session works in by its transcript: its head's, its path's, or the
    /// one it named since (a `/cd`, a resume elsewhere). A start that repeats never
    /// replaces a slot's folder; this does, and the name the old folder gave it.
    /// An absent slot stays absent.
    Cwd {
        /// The session's agent.
        agent_id: AgentId,
        /// The folder, which can be the one it was in.
        cwd: PathBuf,
    },
    /// The CLI's word that `agent_id` is a child of `parent_id` and that the end
    /// of the call that dispatched it is not its end: a CC run that goes on past
    /// its call, or a Kimi subagent, which its own turn's end ends. A slot the
    /// child registers later links under the parent; the word links an unlinked
    /// slot and never registers one, since it is no proof the child lives.
    ParentLink {
        /// The child.
        agent_id: AgentId,
        /// Its parent.
        parent_id: AgentId,
    },
    /// The call of its parent's that runs `agent_id` and returns once the
    /// child does, whatever the outcome (its return, a throw, the user's
    /// interrupt): that call's end ends the child, unless a
    /// [`ParentLink`](Self::ParentLink) says it is not its end. It registers no
    /// slot.
    Dispatched {
        /// The child.
        agent_id: AgentId,
        /// The agent whose call it is.
        parent_id: AgentId,
        /// The call.
        tool_use_id: String,
    },
    /// A session ended — marks the slot exiting (GC'd after the grace window).
    SessionEnd {
        /// The ending agent.
        agent_id: AgentId,
        /// True ONLY when this end's SUBJECT is a CHILD agent ending *as a
        /// child*, on a record its CLI writes once the child's turn is over:
        /// never on a stop whose hook can keep that turn going (CC's and
        /// codex's `SubagentStop`); `captures::no_child_calls_after_its_own_end`
        /// fails a recorded run whose child calls a tool past one before its
        /// next start. Every other constructor stamps `false` on a root end.
        /// The reducer's lifecycle record keys on the stamp: `true`, or any end
        /// of a child it already knows, starts the child's gate on a late
        /// transcript re-registration, and any other `false` from a hook makes
        /// only a hook start revive the root for the straggler window.
        as_child: bool,
    },
    /// Emitted by a watcher once per liveness-probe refresh for EVERY session
    /// id the probe currently vouches for. The reducer ONLY refreshes a
    /// sweep-exemption timestamp for an existing, non-exiting slot — it must
    /// never create a slot, never touch activity state, and never refresh
    /// `last_event_at` (the label/back-fill logic stays driven by real events).
    ProofOfLife {
        /// The vouched-live agent whose sweep-exemption to refresh.
        agent_id: AgentId,
    },
    /// Identity context a hook decoder attaches ahead of a hook event that may
    /// be its session's first sight (an activity event or a turn end), or after
    /// a start, as its pid carrier: hook payloads carry source/session_id/cwd
    /// that those variants don't, so this, not the event, registers an unknown
    /// id. The reducer registers-or-back-fills from it on
    /// the Hook transport ONLY (a JSONL `Identity` is a structural no-op — a
    /// transcript line can be a historical replay).
    Identity {
        /// The agent this identity context describes.
        agent_id: AgentId,
        /// The originating CLI (registry source name).
        source: String,
        /// The CLI's own session identifier.
        session_id: String,
        /// `None` when the payload carries no usable cwd — the registration is
        /// then labelled by its bare prefix, and still reap-exempt — or when it
        /// follows a start, which carries the folder.
        cwd: Option<PathBuf>,
        /// The agent process's pid (+ recycle marker), stamped from the
        /// payload's `_pid` only where the source's focus channel is a shim or
        /// plugin stamp (`patch_identity_pids`), omp's included; a source whose
        /// liveness probe resolves its pid carries `None` here. serde-skipped so
        /// the conformance/scene goldens don't churn on `None`.
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pid: Option<PidIdentity>,
    },
    /// An LLM model/effort OBSERVATION from a source's wire. Both fields are
    /// RAW wire strings (the house RAW-store/interpret-at-paint posture — the
    /// tooltip in `pixtuoid-scene` does the reading). The reducer
    /// updates an EXISTING slot only (unknown id = no-op — a model line never
    /// registers a session) and dedups per field; decoders may emit per
    /// sighting.
    ModelInfo {
        /// The agent this observation is attributed to.
        agent_id: AgentId,
        /// `Some` = a model observation (e.g. `"claude-fable-5"`).
        model: Option<String>,
        /// `Some` = an effort level observation (e.g. `"xhigh"`).
        effort: Option<String>,
    },
    /// The model a hook offers for a CLI whose transcript owns the model: the
    /// reducer sets an EXISTING slot's model from it unless a
    /// [`ModelInfo`](Self::ModelInfo) set it, so a session with no transcript
    /// follows a switch while one with a transcript keeps it the owner, in
    /// either order.
    ModelHint {
        /// The agent this observation is attributed to.
        agent_id: AgentId,
        /// The RAW model string.
        model: String,
    },
    /// Whether ultracode is on: "a Claude Code setting rather than a model
    /// effort level", so it never rides [`ModelInfo`](Self::ModelInfo)'s
    /// effort (<https://code.claude.com/docs/en/model-config#adjust-effort-level>).
    /// The reducer updates an EXISTING slot only.
    Ultracode {
        /// The agent whose setting this is.
        agent_id: AgentId,
        /// `true` once it turns on, `false` once it turns off.
        on: bool,
    },
    /// A FRESH-token spend observation from a source's wire — cache READS are
    /// re-served context, not new spend, and are excluded. Each event is that
    /// reading's DELTA; the reducer accumulates onto an EXISTING slot only
    /// (unknown id = no-op — usage never registers a session).
    #[non_exhaustive]
    Usage {
        /// The agent whose token spend this reading records.
        agent_id: AgentId,
        /// Fresh tokens this reading: new input + cache writes + output.
        fresh_tokens: u64,
        /// The id a wire gives a reading it can repeat: an id counts once per
        /// agent. `None` counts every time, since an id is the only thing that
        /// tells a repeat from an equal new reading.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reading_id: Option<String>,
        /// Its id across its source's transcripts, where its wire names one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        copy_id: Option<CopyId>,
    },
    /// Whether a transcript reader is replaying what `agent_id`'s transcript
    /// already held. An event carries no time, and not every CLI stamps its
    /// lines, so no clock can tell a replay from live work: a JSONL event counts
    /// toward [`Today`](crate::state::Today), or starts a turn whose end rides a
    /// hook, only once this has said `false`.
    /// Never registers a session.
    Backlog {
        /// The agent whose events the reader is reading.
        agent_id: AgentId,
        /// `true` ahead of a replay and `false` after it; a live read opens with `false` alone.
        replaying: bool,
    },
}

/// What a [`AgentEvent::UserActionRequest`] says beside its reason: the keys its
/// wire names, each `None` where it names nothing, and who may decide it.
///
/// `#[non_exhaustive]`: keeps adding a key non-breaking
/// ([Cargo's SemVer guide](https://doc.rust-lang.org/1.100.0/cargo/reference/semver.html#struct-add-public-field-when-no-private)).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct RequestKeys {
    /// The gated call's id, or the question's own where its answer names that.
    pub tool_use_id: Option<String>,
    /// The gated tool's wire name.
    pub tool_name: Option<String>,
    /// The turn, which can be over, as [`AgentEvent::ToolUsePending`]'s can.
    pub turn: Option<TurnKey>,
    /// Which of its call's waits this is, where one call can wait more than once.
    pub(crate) request_id: Option<String>,
    /// The call that dispatched the gated one, or that the question is about.
    pub parent_tool_use_id: Option<String>,
    /// Whether the CLI's own reviewer may decide it in the user's place.
    pub(crate) reviewer_may_decide: bool,
    /// Whether it is an elicitation whose wire gives it no id.
    pub(crate) elicitation: bool,
    /// Who asks.
    pub(crate) asker: Asker,
}

impl RequestKeys {
    /// The keys of a request one id's end answers, or of one naming nothing.
    pub(crate) fn ended_by(id: Option<&str>) -> Self {
        Self {
            tool_use_id: id.map(str::to_owned),
            ..Self::default()
        }
    }
}

/// Who raises a [`AgentEvent::UserActionRequest`]: its wire can name a session
/// for a request of one of that session's subagents. The decoder of a CLI named
/// below cites the wire it reads.
///
/// `#[non_exhaustive]`: keeps adding an asker non-breaking.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum Asker {
    /// The agent the event names.
    #[default]
    Named,
    /// That agent, unless one below it waits on the user already: the wire can't
    /// tell their requests apart (Claude Code's `permission_prompt`).
    NamedOrBelow,
    /// The only one, of that agent and those below it, whose last call to start
    /// is in flight and was not answered since, about that call; that agent where
    /// none or several have one. For a wire that asks about each call before it
    /// announces the next (grok's `permission_prompt`).
    SoleUnanswered,
}

impl Asker {
    fn is_named(&self) -> bool {
        *self == Self::Named
    }
}

/// What answered an agent's request. The decoder of a CLI named below cites the
/// wire it reads.
///
/// `#[non_exhaustive]`: keeps adding a resolution non-breaking.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum Resolution {
    /// The turn stopped with nothing left pending (codex's `Stop`).
    Turn(TurnKey),
    /// The user approved the call its wait named, which runs on (omp's
    /// `tool_approval_resolved`).
    Approved(String),
    /// The CLI's own reviewer decides this turn's approvals, those still to
    /// come included (codex's `turn_context`).
    Reviewer(TurnKey),
    /// The user answered what the agent asked, an elicitation aside, on a wire
    /// that names no question (codewhale's `session_busy`, grok's next call).
    Answered,
    /// A subagent of the agent's started, on a wire that doesn't name its
    /// dispatch (grok's `subagent_start`): [`Self::Approved`] for the agent's last
    /// call to start, where that is a dispatch in flight, not answered since.
    SubagentStarted,
    /// The user answered the agent's oldest elicitation: its wire names none, and
    /// the others wait behind the one on screen (Claude Code's
    /// `elicitation_response`, <https://code.claude.com/docs/en/hooks#notification>).
    Elicitation,
}

/// An id unique across every transcript of its source, so a line repeating it
/// in another transcript repeats the same work: a [`AgentEvent::Usage`] or
/// [`AgentEvent::ToolUseStart`] under one counts for the first of its source's
/// agents to read it, while any of them holds it and for `COPY_RETENTION`
/// after. An id unique in one transcript alone stays a `reading_id` or
/// `tool_use_id`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct CopyId(String);

impl CopyId {
    /// The id `id`, which the caller vouches is unique across its source.
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }
}

/// A stamped agent pid PLUS the kernel start marker read when it was stamped
/// ([`pid_start_marker`]) — together they name ONE process incarnation, so a
/// focus click can refuse a RECYCLED pid: re-read the marker, and a mismatch
/// (or a dead pid) means this is not the process the hook came from.
/// `started: None` = that read found no marker; the click-time guard then skips
/// the identity check, so a markerless stamp retains a recycled-pid residual
/// until the stale sweep.
///
/// `non_exhaustive`: cross-crate construction goes through
/// [`PidIdentity::new`], so a future identity component is a non-breaking add.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[non_exhaustive]
pub struct PidIdentity {
    /// The agent CLI's OS pid (`pid_t`; matches `DaemonPresence.current_pid`).
    pub pid: i32,
    /// Opaque per-OS start marker — equality-only, see [`pid_start_marker`].
    pub started: Option<u64>,
}

impl PidIdentity {
    /// Bundle a pid with its start marker (`None` where the OS can't provide one).
    pub fn new(pid: i32, started: Option<u64>) -> Self {
        Self { pid, started }
    }
}

impl AgentEvent {
    /// A token reading with no copy id ([`with_copy_id`](Self::with_copy_id)
    /// sets one). THE constructor outside this crate, so a field it gains is a
    /// non-breaking add.
    pub fn usage(agent_id: AgentId, fresh_tokens: u64, reading_id: Option<String>) -> Self {
        AgentEvent::Usage {
            agent_id,
            fresh_tokens,
            reading_id,
            copy_id: None,
        }
    }

    /// A tool call's start with no copy id ([`with_copy_id`](Self::with_copy_id)
    /// sets one). THE constructor outside this crate, so a field it gains is a
    /// non-breaking add.
    pub fn tool_use_start(
        agent_id: AgentId,
        tool_use_id: Option<String>,
        detail: Option<ToolDetail>,
    ) -> Self {
        AgentEvent::ToolUseStart {
            agent_id,
            tool_use_id,
            detail,
            copy_id: None,
        }
    }

    /// This reading or call, under `id`; any other event as it was.
    #[must_use]
    pub fn with_copy_id(mut self, id: CopyId) -> Self {
        match &mut self {
            AgentEvent::Usage { copy_id, .. } | AgentEvent::ToolUseStart { copy_id, .. } => {
                *copy_id = Some(id);
            }
            _ => {}
        }
        self
    }

    /// A hook `Identity` event with `pid: None` — the pid is stamped LATER by
    /// the daemon's `_pid` peek (`patch_identity_pids`), never at decode. THE
    /// constructor every source's custom decoder mints its `Identity` through,
    /// so a future field addition lands in ONE place.
    pub(crate) fn identity(
        agent_id: AgentId,
        source: impl Into<String>,
        session_id: impl Into<String>,
        cwd: Option<PathBuf>,
    ) -> Self {
        AgentEvent::Identity {
            agent_id,
            source: source.into(),
            session_id: session_id.into(),
            cwd,
            pid: None,
        }
    }

    /// A turn end naming no turn: THE constructor every decoder whose wire
    /// names none mints one through, so a field it gains lands here and in
    /// [`Self::keyed_turn_end`], never at a decoder.
    pub(crate) fn turn_end(agent_id: AgentId) -> Self {
        AgentEvent::TurnEnd {
            agent_id,
            turn: None,
        }
    }

    /// A turn end naming its turn.
    pub(crate) fn keyed_turn_end(agent_id: AgentId, turn: TurnKey) -> Self {
        AgentEvent::TurnEnd {
            agent_id,
            turn: Some(turn),
        }
    }

    /// A model observation of whichever of `model` and `effort`
    /// [decodes](Self::decoded_model_fact); `None` when neither does. THE
    /// constructor every decoder mints one through, so a field it gains lands
    /// here, never at a decoder.
    pub(crate) fn model_info(
        agent_id: AgentId,
        model: Option<&str>,
        effort: Option<&str>,
    ) -> Option<Self> {
        let (model, effort) = (
            Self::decoded_model_fact(model),
            Self::decoded_model_fact(effort),
        );
        (model.is_some() || effort.is_some()).then_some(AgentEvent::ModelInfo {
            agent_id,
            model,
            effort,
        })
    }

    /// A model hint, `None` unless `model` [decodes](Self::decoded_model_fact).
    pub(crate) fn model_hint(agent_id: AgentId, model: Option<&str>) -> Option<Self> {
        Self::decoded_model_fact(model).map(|model| AgentEvent::ModelHint { agent_id, model })
    }

    /// The one rule both model constructors decode a fact by: dropped when
    /// empty, else capped at decode.
    fn decoded_model_fact(fact: Option<&str>) -> Option<String> {
        fact.filter(|s| !s.is_empty())
            .map(|s| decoder::ellipsize(s, decoder::MAX_DECODED_FIELD_CHARS))
    }

    /// A request for the user's action. THE constructor every site mints one
    /// through, so a field it gains lands in ONE place: a field of
    /// [`RequestKeys`], which a keyless site leaves at its default.
    pub fn user_action_request(
        agent_id: AgentId,
        reason: Option<String>,
        keys: RequestKeys,
    ) -> Self {
        let RequestKeys {
            tool_use_id,
            tool_name,
            turn,
            request_id,
            parent_tool_use_id,
            reviewer_may_decide,
            elicitation,
            asker,
        } = keys;
        AgentEvent::UserActionRequest {
            agent_id,
            reason,
            tool_use_id,
            tool_name,
            turn,
            request_id,
            parent_tool_use_id,
            reviewer_may_decide,
            elicitation,
            asker,
        }
    }

    /// The agent id this event concerns (every variant carries one).
    pub fn agent_id(&self) -> AgentId {
        match self {
            AgentEvent::SessionStart { agent_id, .. } => *agent_id,
            AgentEvent::ToolUseStart { agent_id, .. } => *agent_id,
            AgentEvent::ToolUseEnd { agent_id, .. } => *agent_id,
            AgentEvent::Reply { agent_id, .. } => *agent_id,
            AgentEvent::ToolUsePending { agent_id, .. } => *agent_id,
            AgentEvent::TurnStart { agent_id, .. } => *agent_id,
            AgentEvent::TurnSentOn { agent_id, .. } => *agent_id,
            AgentEvent::TurnEnd { agent_id, .. } => *agent_id,
            AgentEvent::TurnNamed { agent_id, .. } => *agent_id,
            AgentEvent::UserActionRequest { agent_id, .. } => *agent_id,
            AgentEvent::UserActionResolved { agent_id, .. } => *agent_id,
            AgentEvent::Rename { agent_id, .. } => *agent_id,
            AgentEvent::LabelHint { agent_id, .. } => *agent_id,
            AgentEvent::ParentLink { agent_id, .. } => *agent_id,
            AgentEvent::Dispatched { agent_id, .. } => *agent_id,
            AgentEvent::SessionEnd { agent_id, .. } => *agent_id,
            AgentEvent::ProofOfLife { agent_id, .. } => *agent_id,
            AgentEvent::Identity { agent_id, .. } => *agent_id,
            AgentEvent::ModelInfo { agent_id, .. } => *agent_id,
            AgentEvent::ModelHint { agent_id, .. } => *agent_id,
            AgentEvent::Ultracode { agent_id, .. } => *agent_id,
            AgentEvent::Cwd { agent_id, .. } => *agent_id,
            AgentEvent::Usage { agent_id, .. } => *agent_id,
            AgentEvent::Backlog { agent_id, .. } => *agent_id,
        }
    }

    /// Whether this event is a turn's traffic: a call, a turn bracket, or a
    /// request for the user and its answer; never [`Backlog`](Self::Backlog),
    /// the reader's own word, nor [`ProofOfLife`](Self::ProofOfLife), which
    /// vouches a visible slot and must never create one.
    pub(crate) fn is_turn_traffic(&self) -> bool {
        match self {
            AgentEvent::ToolUseStart { .. }
            | AgentEvent::ToolUseEnd { .. }
            | AgentEvent::ToolUsePending { .. }
            | AgentEvent::TurnStart { .. }
            | AgentEvent::TurnSentOn { .. }
            | AgentEvent::TurnEnd { .. }
            | AgentEvent::UserActionRequest { .. }
            | AgentEvent::UserActionResolved { .. } => true,
            AgentEvent::SessionStart { .. }
            | AgentEvent::Reply { .. }
            | AgentEvent::TurnNamed { .. }
            | AgentEvent::Rename { .. }
            | AgentEvent::LabelHint { .. }
            | AgentEvent::ParentLink { .. }
            | AgentEvent::Dispatched { .. }
            | AgentEvent::SessionEnd { .. }
            | AgentEvent::ProofOfLife { .. }
            | AgentEvent::Identity { .. }
            | AgentEvent::ModelInfo { .. }
            | AgentEvent::ModelHint { .. }
            | AgentEvent::Ultracode { .. }
            | AgentEvent::Cwd { .. }
            | AgentEvent::Usage { .. }
            | AgentEvent::Backlog { .. } => false,
        }
    }

    /// Each wire id this event names a record by, mutably, for a host that
    /// replays a script under fresh ids. Every field of a variant carrying
    /// one is named here, so a field it gains fails to compile until sorted.
    #[doc(hidden)]
    pub fn merge_keys_mut(&mut self) -> MergeKeysMut<'_> {
        let mut parent = None;
        let (id, turn) = match self {
            AgentEvent::ToolUseStart {
                agent_id: _,
                tool_use_id,
                detail: _,
                copy_id: _,
            }
            | AgentEvent::ToolUseEnd {
                agent_id: _,
                tool_use_id,
            } => (tool_use_id.as_mut(), None),
            AgentEvent::ToolUsePending {
                agent_id: _,
                tool_use_id,
                tool_name: _,
                turn,
                parent_tool_use_id,
            } => {
                parent = parent_tool_use_id.as_mut();
                (Some(tool_use_id), turn.as_mut())
            }
            AgentEvent::UserActionRequest {
                agent_id: _,
                reason: _,
                tool_use_id,
                tool_name: _,
                turn,
                // Its call's record scopes it, under the call's own id.
                request_id: _,
                parent_tool_use_id,
                reviewer_may_decide: _,
                elicitation: _,
                asker: _,
            } => {
                parent = parent_tool_use_id.as_mut();
                (tool_use_id.as_mut(), turn.as_mut())
            }
            AgentEvent::UserActionResolved { agent_id: _, by } => match by {
                Resolution::Approved(id) => (Some(id), None),
                Resolution::Turn(turn) | Resolution::Reviewer(turn) => (None, Some(turn)),
                Resolution::Answered | Resolution::SubagentStarted | Resolution::Elicitation => {
                    (None, None)
                }
            },
            AgentEvent::TurnStart {
                agent_id: _,
                turn,
                at: _,
            }
            | AgentEvent::TurnSentOn {
                agent_id: _,
                turn,
                at: _,
            }
            | AgentEvent::TurnNamed { agent_id: _, turn } => (None, Some(turn)),
            AgentEvent::TurnEnd { agent_id: _, turn } => (None, turn.as_mut()),
            AgentEvent::Usage {
                agent_id: _,
                fresh_tokens: _,
                reading_id,
                copy_id: _,
            } => (reading_id.as_mut(), None),
            AgentEvent::Reply {
                agent_id: _,
                reply_id,
            } => (Some(reply_id), None),
            AgentEvent::Dispatched {
                agent_id: _,
                parent_id: _,
                tool_use_id,
            } => (Some(tool_use_id), None),
            AgentEvent::SessionStart { .. }
            | AgentEvent::Rename { .. }
            | AgentEvent::LabelHint { .. }
            | AgentEvent::ParentLink { .. }
            | AgentEvent::SessionEnd { .. }
            | AgentEvent::ProofOfLife { .. }
            | AgentEvent::Identity { .. }
            | AgentEvent::ModelInfo { .. }
            | AgentEvent::ModelHint { .. }
            | AgentEvent::Ultracode { .. }
            | AgentEvent::Cwd { .. }
            | AgentEvent::Backlog { .. } => (None, None),
        };
        MergeKeysMut { id, turn, parent }
    }
}

/// The wire ids an event names its records by ([`AgentEvent::merge_keys_mut`]).
#[doc(hidden)]
#[derive(Debug)]
#[non_exhaustive]
pub struct MergeKeysMut<'a> {
    /// Its call's, its reading's or its reply's id.
    pub id: Option<&'a mut String>,
    /// Its turn.
    pub turn: Option<&'a mut TurnKey>,
    /// The call that dispatched its call.
    pub parent: Option<&'a mut String>,
}

/// The PRIMARY on-disk root a source resolves, through the SAME
/// `default_paths()` the driver calls — a second copy of the resolution is the
/// #880 defect one layer up. `None` = no such root (a daemon is port-keyed; a
/// hook-only CLI's config root lives with its install target; the CLI resolves
/// no home). omp watches
/// further profile roots beyond this one (`omp_profile_sessions_dirs`).
///
/// LOCKSTEP with [`registry::SourceDescriptor::home_env`]: a row declaring an
/// override with no `root` fails
/// `every_declared_home_env_actually_moves_that_sources_root`.
/// Internal cross-crate helper, not a stable API.
#[doc(hidden)]
#[cfg(feature = "native")]
pub fn resolved_source_root(name: &str) -> Option<std::path::PathBuf> {
    registry::descriptor_for(name)?.native.root?()
}

/// The name the CLI behind a source id (an [`AgentSlot::source`]) goes by, or
/// `None` for an id with no registry row. Public so a device names an agent's
/// CLI as the office does, not from a second table.
///
/// ```
/// use pixtuoid_core::source::{copilot, display_name};
///
/// assert_eq!(display_name(copilot::SOURCE_NAME), Some("Copilot CLI"));
/// assert_eq!(display_name("not-a-source"), None);
/// ```
///
/// [`AgentSlot::source`]: crate::state::AgentSlot::source
pub fn display_name(source: &str) -> Option<&'static str> {
    registry::descriptor_for(source).map(|d| d.display_name)
}

/// Antigravity (Google IDE CLI) transcript source: decoder + `Source` adapter.
pub mod antigravity;
// All the tokio/notify/libc FFI in the crate lives behind `native`, gated out
// of a wasm (`--no-default-features`) build; the per-source modules below stay
// compiled because their pure DECODERS feed the registry, with each one's
// runtime half in a `source/<cli>/native.rs` sub-module.
#[cfg(feature = "native")]
pub(crate) mod cc_probe;

/// Read a regular file's first `cap` bytes, fewer only where it ends: the one
/// spelling for every capped read of a file's start in `source/`. Probes re-read
/// theirs on every refresh, so an unbounded read lets a junk or runaway file
/// balloon a per-scan allocation; a file cut at `cap` is the caller's to judge.
/// The CAP stays at the call site, where its sizing rationale lives.
#[cfg(any(feature = "native", feature = "harness"))]
pub(crate) fn read_bounded_bytes(path: &std::path::Path, cap: u64) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let mut open = std::fs::OpenOptions::new();
    open.read(true);
    // A FIFO's read-only open waits for a writer, holding the caller's thread
    // for good; O_NONBLOCK returns at once
    // (<https://pubs.opengroup.org/onlinepubs/9799919799/functions/open.html>).
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut open, libc::O_NONBLOCK);
    let file = open.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    let mut bytes = Vec::new();
    file.take(cap).read_to_end(&mut bytes)?;
    Ok(bytes)
}
pub(crate) mod admit;
/// Claude Code transcript source: line/hook decoders + the `Source` adapter.
pub mod claude_code;
pub mod codewhale;
pub mod codex;
pub mod copilot;
pub mod daemon;
pub mod decoder;
pub mod drift;
pub mod dsh;
#[cfg(feature = "native")]
pub(crate) mod exit_watch;
#[cfg(feature = "native")]
pub(crate) mod fd_probe;
#[cfg(any(feature = "native", feature = "harness"))]
pub(crate) mod first_sight;
pub mod grok;
pub mod hermes;
#[cfg(feature = "native")]
/// The shared hook socket listener + router every CLI's hook shim connects to.
pub mod hook;
pub mod jcode;
#[cfg(feature = "native")]
/// The JSONL transcript watcher: tails per-session `.jsonl` files with the
/// first-sight gate + liveness probe ladder.
pub mod jsonl;
pub mod kimi;
#[cfg(all(target_os = "macos", feature = "native"))]
pub(crate) mod kqueue;
#[cfg(feature = "native")]
/// `SourceManager` — spawns sources and surfaces a fatal source exit as `SourceDeath`.
pub mod manager;
#[cfg(feature = "native")]
mod native;
#[cfg(feature = "native")]
pub use native::{DynSource, Source, TaggedReceiver, TaggedSender};
pub mod omp;
pub mod openclaw;
pub mod opencode;
#[cfg(feature = "native")]
mod proc_start;
// `doc(hidden)`: plumbing for the binary's Linux focus walk; a Linux-only item
// in the published API would make `just api-surface`'s golden host-dependent.
#[cfg(all(feature = "native", target_os = "linux"))]
#[doc(hidden)]
pub use proc_start::pid_parent;
#[cfg(feature = "native")]
pub use proc_start::pid_start_marker;
pub mod reasonix;
// `doc(hidden)`: an internal fact table, `pub` only for this workspace's own
// crates, whose field changes cargo-semver-checks lets through, since it skips a path docs hide:
// https://github.com/obi1kenobi/trustfall-rustdoc-adapter/blob/b24088502d1cc1fcdbdb5037407e3a90c4e33b18/src/rustdoc_schema.graphql#L1360-L1365
#[doc(hidden)]
pub mod registry;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_model_observation_drops_each_empty_value() {
        // An empty value would replace the one the slot shows.
        let a = AgentId::from_parts("copilot", "s");
        let observed = |model: Option<&str>, effort: Option<&str>| AgentEvent::ModelInfo {
            agent_id: a,
            model: model.map(str::to_owned),
            effort: effort.map(str::to_owned),
        };
        assert_eq!(
            AgentEvent::model_info(a, Some(""), Some("high")),
            Some(observed(None, Some("high")))
        );
        assert_eq!(
            AgentEvent::model_info(a, Some("gpt-4.1"), Some("")),
            Some(observed(Some("gpt-4.1"), None))
        );
        assert_eq!(AgentEvent::model_info(a, Some(""), Some("")), None);
    }

    #[cfg(all(unix, any(feature = "native", feature = "harness")))]
    #[test]
    fn a_bounded_read_refuses_a_fifo_without_waiting_for_a_writer() {
        let dir = tempfile::tempdir().expect("dir");
        let fifo = dir.path().join("meta.json");
        let made = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .expect("mkfifo");
        assert!(made.success());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || tx.send(read_bounded_bytes(&fifo, 64).is_err()));
        assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(5)), Ok(true));
    }
}
