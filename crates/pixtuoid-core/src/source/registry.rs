//! ONE row per agent CLI. A column must BOTH be picked by NAME by a generic caller
//! AND be depended on by production, not merely reported (`should_seed_at_eof`
//! fails that half). Exempt: `home_env`, the QUESTION a struct
//! literal forces since a checklist let three sources ship an unverified resolver
//! (#880/#343/#342/#195), and every path doctor checks, in the `Native` column.

use crate::source::decoder::DecodeResult as Result;
#[cfg(all(feature = "native", feature = "harness"))]
use crate::source::decoder::TailActivity;
#[cfg(feature = "native")]
use crate::source::jsonl::{ActivityRecency, CwdDeriver, PathLabel};
use serde_json::{Map, Value};

use crate::source::decoder::{
    CwdExtractor, HeadFilter, IdDeriver, LineDecoder, MetaFile, ParentExtractor, PathClassifier,
    Tools, default_id_from_path, extract_top_level_cwd,
};
use crate::source::{
    AgentEvent, antigravity, claude_code, codewhale, codex, copilot, dsh, grok, hermes, jcode,
    kimi, omp, openclaw, opencode, reasonix,
};

/// The wire NAME of the per-call tool id in this source's hook payload, read by
/// the shared arms. It is a registry row and not a per-source copy of those arms
/// because reading the wrong name is SILENT — the field is optional, so a
/// mis-spelling is indistinguishable from an absent id, and every kimi tool call
/// decoded to `None` for the whole source's life.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ToolIdKey {
    /// `tool_use_id` — Claude Code's spelling, and every CC-shaped payload's
    /// but Kimi's.
    ToolUse,
    /// `tool_call_id` — Kimi's (capture-verified: `kimi/fixtures/tool-run-hermetic` never
    /// carries `tool_use_id`).
    ToolCall,
}

impl ToolIdKey {
    /// The JSON key to read the per-call id from.
    pub const fn wire_name(self) -> &'static str {
        match self {
            Self::ToolUse => "tool_use_id",
            Self::ToolCall => "tool_call_id",
        }
    }
}

/// The JSON object a hook or presence decoder reads, so none re-checks its shape.
pub(crate) type HookObject = Map<String, Value>;

/// Where a source's hook payloads name their event and session, the two fields
/// the hook plane keys on. `decoder::Hook::read` reads the event, and
/// `decoder::Hook::session` the session, each breadcrumbing its absence, so no
/// arm need spell either.
#[derive(Debug, Clone, Copy)]
pub struct Envelope {
    /// The top-level field naming the event.
    pub(crate) event_field: &'static str,
    pub(crate) session_field: SessionField,
}

/// Where a payload's session id sits.
#[derive(Debug, Clone, Copy)]
pub(crate) struct SessionField {
    /// The top-level object holding it, `None` for the payload's top level.
    pub(crate) within: Option<&'static str>,
    /// Its name, as a missing-field breadcrumb names it.
    pub(crate) field: &'static str,
}

/// A source's own hook arms: `Ok(None)` for an event they have no arm for.
pub(crate) type HookArms = fn(&crate::source::decoder::Hook<'_>) -> Result<Option<Vec<AgentEvent>>>;

/// Whether a payload stamped with the source was cross-fired: fired by another
/// program that runs the same hook config. Such a payload decodes to nothing,
/// quietly, before its envelope is read, since it need not name the event the
/// envelope requires.
pub(crate) type CrossFire = fn(&HookObject) -> bool;

/// How a source's hook payloads decode, TYPED by what its arms' `Ok(None)`
/// means, so a [`Self::ClaimsAll`] row has no shared-arm setting it would never
/// read.
#[derive(Debug, Clone, Copy)]
pub enum HookDecoding {
    /// The shared CC-shaped arms, on `decoder::SHARED_ENVELOPE`, which `extend` EXTENDS:
    /// its `Ok(None)` falls through to them.
    Shared {
        /// The per-call tool id's wire name.
        tool_id_key: ToolIdKey,
        extend: HookArms,
        cross_fired: Option<CrossFire>,
    },
    /// CLAIMS every event: a source whose payload keys or event names the shared
    /// arms can't read, whose arms handle EVERYTHING and construct their own
    /// AgentIds; their
    /// `Ok(None)` is an unknown event, never a fall-through to the shared arms.
    ClaimsAll {
        envelope: Envelope,
        decode: HookArms,
        cross_fired: Option<CrossFire>,
    },
}

impl HookDecoding {
    /// Where its payloads name their event and session.
    pub(crate) fn envelope(&self) -> Envelope {
        match self {
            Self::Shared { .. } => crate::source::decoder::SHARED_ENVELOPE,
            Self::ClaimsAll { envelope, .. } => *envelope,
        }
    }

    pub(crate) fn cross_fired(&self) -> Option<CrossFire> {
        match self {
            Self::Shared { cross_fired, .. } | Self::ClaimsAll { cross_fired, .. } => *cross_fired,
        }
    }
}

/// Reducer-facing capability flags — stable facts about how pixtuoid hears the
/// source, its wire protocol and the liveness authorities run over it, NOT
/// policy names, so a future CLI picks values truthfully and the policy falls
/// out.
#[derive(Debug, Clone, Copy)]
pub(crate) struct SourceCaps {
    /// Can a session end, on some surface or platform pixtuoid supports, with
    /// nothing reporting it: no end signal on its wire, and no liveness
    /// authority covering it once armed (a probe ladder, `hook::HookPidWatch`)?
    /// An abrupt exit counts: a kill, a crash, a closed terminal. Then the stale
    /// sweep is the only reaper that session gets.
    pub(crate) exits_can_go_unseen: bool,
    /// On every surface pixtuoid hears the source on, does each turn the user
    /// prompts bring a live-but-swept session back as it starts: through a hook
    /// event the reducer registers on (`SessionStart`, `Identity`), or a
    /// transcript line the watcher reads as life (`first_sight::Life::Lives`)?
    /// A surface where only a tool call, or the turn's end, brings it back makes
    /// it false.
    pub(crate) re_registers_each_turn: bool,
    /// Does a delegating PARENT's own stream go quiet, with no child's events
    /// counted on to keep it fresh (`scope::refresh_lineage`)?
    pub(crate) delegations_are_hook_silent: bool,
    /// What a subagent dispatch's end says about its child.
    pub(crate) child_end_inference: ChildEndInference,
    /// How each turn's start and its end arrive, where its wire carries both,
    /// the end on every in-process exit but those its row names: an open turn
    /// then shows the agent running between its items. `None` on
    /// any other source, where a start with no sure end would hold Running until
    /// the stale sweep. The hermetic profile names the scenario recording each
    /// exit.
    pub(crate) brackets_turns: Option<Brackets>,
    /// Does no other call start while a call of its [`Tools::asking`] is open, bar
    /// the cases its row names, and can that call end unreported? Then its
    /// agent's next pre-use ends it, which in those cases can be too early.
    pub(crate) asking_calls_run_alone: bool,
}

/// How a source's turn brackets arrive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Brackets {
    /// One ordered stream carries the starts and the ends.
    OneStream,
    /// The starts and the ends arrive in no order between them, as on two
    /// transports: a start counts only by its [`AgentEvent::TurnStart`]'s `at`,
    /// so the decoder gives one.
    Split,
}

/// What a subagent dispatch's end says about its child. A child's own end is
/// its CLI's record, as [`AgentEvent::SessionEnd`]'s `as_child` defines it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ChildEndInference {
    /// Nothing: a dispatch can return while its child runs, or the decoder reads
    /// no dispatch. Its decoder's `as_child` end is the record, or the end of the
    /// call an [`AgentEvent::Dispatched`] names.
    None,
    /// Its child returned: the dispatch blocks until then, its end names no call
    /// and no end event names the child, so the end walks the parent's subtree
    /// out. Where the end names its call, the decoder ties the child to that
    /// call with an [`AgentEvent::Dispatched`] instead.
    UntrackedTaskEnd,
    /// Nothing, and the child is a session that outlives its turns: only its
    /// deletion ends it.
    Durable,
    /// Nothing, and the child's own turn end is its end: its CLI writes that
    /// record once every hook has decided, while its stop is a gate a hook can
    /// veto. The end of the turn its hooks last named
    /// ([`AgentEvent::TurnNamed`](crate::AgentEvent::TurnNamed)) ends it, or,
    /// with no hook naming one, any applied end. Its next turn is its next
    /// life: a hook's start brings it back, and so does its transcript's start
    /// of that turn after that end
    /// ([`Reducer::authorizes`](crate::state::reducer::Reducer::authorizes)).
    OwnTurnEnd,
}

impl SourceCaps {
    /// All-false caps for a `Daemon` source: it creates no `AgentSlot`s to reap.
    pub(crate) const INERT_DAEMON: SourceCaps = SourceCaps {
        exits_can_go_unseen: false,
        re_registers_each_turn: false,
        delegations_are_hook_silent: false,
        child_end_inference: ChildEndInference::None,
        brackets_turns: None,
        asking_calls_run_alone: false,
    };

    /// The short-idle-reaper policy, derived: it pays off only where the sweep
    /// alone ends some session (`exits_can_go_unseen`), and its false positive,
    /// a live idle slot no probe vouches for (`PROOF_OF_LIFE_TTL`), must
    /// self-heal (`re_registers_each_turn`).
    pub(crate) fn short_idle_reap(&self) -> bool {
        self.exits_can_go_unseen && self.re_registers_each_turn
    }
}

/// One agent CLI's cross-source facts: `const` data with fn pointers.
#[derive(Debug)]
pub struct SourceDescriptor {
    /// Stable lowercase id — MUST equal the module's `SOURCE_NAME`.
    pub name: &'static str,
    /// Its name on Sources and onboarding rows, notices, install remedies, mascot card, site and a
    /// device; doctor names a CLI by [`Self::name`].
    pub display_name: &'static str,
    /// Exactly 2 chars; opens the name a slot registers under.
    pub label_prefix: &'static str,
    /// The CLI version this build's decoder + fixtures were last verified
    /// against: the release, prerelease included (`0.2.0-rc.2`), never a
    /// build id. Every capture of the source is recorded at it
    /// (`every_capture_is_recorded_at_its_sources_pin`).
    pub verified_version: &'static str,
    /// argv to probe the installed CLI version. `None` = no stable CLI binary;
    /// `doctor` runs it best-effort and degrades to "version: unknown".
    pub version_probe: Option<&'static [&'static str]>,
    /// The CLI-specific env var relocating the root
    /// [`crate::source::resolved_source_root`] reports. Compiler-forced, which
    /// is the recurrence gate for the #880 class; pinned truthful by
    /// `every_declared_home_env_actually_moves_that_sources_root`.
    ///
    /// **`None` does NOT mean "no override exists".** A hook-only source's root
    /// is its installer's config path, binary-side and out of core's reach —
    /// `OPENCODE_CONFIG_DIR` and `REASONIX_HOME` are declared there. Where a CLI
    /// has several (omp), this names the most direct one.
    pub home_env: Option<&'static str>,
    /// What KIND of source this is. Consumers read through the accessors so the
    /// enum shape stays an internal detail.
    pub(crate) kind: SourceKind,
    #[cfg(feature = "native")]
    pub(crate) native: Native,
}

/// The transcript half of an `Agent` row. Bundling the fns makes the
/// all-or-nothing pairing structural: a row is either transcript-bearing (every
/// fn) or hook-only (`transcript: None`), never half-populated.
#[derive(Debug)]
pub(crate) struct Transcript {
    /// JSONL line decoder.
    pub(crate) line_decoder: LineDecoder,
    /// How this source's transcript PATH becomes the session id its
    /// `SessionStart` is keyed on. Read by the JSONL watcher AND by the offline
    /// `harness::Drive` — ONE derivation, so a driven transcript keys exactly as
    /// production does. `default_id_from_path` is the path-keyed default.
    pub(crate) id_from_path: IdDeriver,
    /// What each `.jsonl` file under this source's root is by path. Read by the
    /// JSONL watcher and by any offline driver that WALKS a tree, as a census
    /// over every file counts files production never reads; a decoder whose
    /// records share its transcripts' tree routes by the same function.
    /// `every_path_a_session` is the default.
    #[cfg_attr(
        not(any(feature = "native", feature = "harness")),
        expect(dead_code, reason = "only a tree walk reads it")
    )]
    pub(crate) classifier: PathClassifier,
    /// Which of the files `classifier` takes as sessions hold one to show
    /// ([`HeadVerdict`](crate::source::decoder::HeadVerdict)); `None` takes every
    /// one. Read by the same walkers, for the same reason.
    #[cfg_attr(
        not(any(feature = "native", feature = "harness")),
        expect(dead_code, reason = "only a tree walk reads it")
    )]
    pub(crate) head_filter: Option<HeadFilter>,
    /// The file its CLI writes beside a transcript about the session, which
    /// the walkers read once it registers; `None` for a source that writes
    /// none.
    #[cfg_attr(
        not(any(feature = "native", feature = "harness")),
        expect(dead_code, reason = "only a tree walk reads it")
    )]
    pub(crate) meta_file: Option<MetaFile>,
    /// The folder a transcript line names
    /// ([`FolderFields`](crate::source::first_sight::FolderFields)). The walker
    /// dispatches by the SCANNED source, so one source's shape is never tried
    /// against another's transcript.
    pub(crate) cwd_extractor: CwdExtractor,
    /// The parent that same line names: one on another line is never read.
    #[cfg_attr(
        not(any(feature = "native", feature = "harness")),
        expect(dead_code, reason = "only a tree walk reads it")
    )]
    pub(crate) parent_extractor: Option<ParentExtractor>,
    #[cfg(feature = "native")]
    pub(crate) native: NativeTranscript,
}

/// Where this source's OS pid comes from — a DATA-only capability, which a wasm
/// build reads too; a click-time probe rides the row's native column
/// (`SourceDescriptor::focus_probe`). ONE source of truth
/// for the focus stamp gate, the hook exit-watch binding and the doctor report
/// bucketing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusChannel {
    /// The shim RESOLVES the CLI's pid into `_pid` by walking past the runner's
    /// interposed shell (`pixtuoid-hook`'s `cli_pid`), which need NOT exec-replace itself
    /// with the shim (#896). How far to trust the resolved pid is the [`Corroboration`].
    ShimStamp(Corroboration),
    /// The source's own runtime stamps `_pid` — cross-platform, and survives
    /// even where the shim sends nothing.
    PluginStamp,
    /// The source's runtime stamps a background server's `_pid`, which every
    /// session shares and no window owns: the exit watch binds it, a focus
    /// click no-ops.
    ServerStamp,
    /// The click resolves through a recycle-guarded liveness probe; hook
    /// stamps are never trusted (the shim resolves the nearest non-shell
    /// ancestor, not necessarily the CLI). The probe is the row's `focus_probe`.
    TranscriptProbe,
    /// No pid channel — a focus click silently no-ops (the ONE failure rule).
    Unsupported,
}

/// How many sightings a shim-resolved pid needs before the exit watch acts on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Corroboration {
    /// A wrapper the walk does not recognise can sit between the CLI and our
    /// hook command (#896), so the resolved pid may not be the CLI:
    /// `HookPidWatch` waits for a second consecutive sighting.
    Twice,
    /// The runner reaches our hook command only through a shell the walk
    /// recognises, so the first sighting is the CLI. The second can never come
    /// from a turn that ends the process (its parent is gone before the shim walks).
    OnceViaShell,
}

impl FocusChannel {
    /// Whether a hook-payload `_pid` stamp is this session's own focusable
    /// process.
    pub(crate) fn stamps_focus_pid(self) -> bool {
        matches!(self, FocusChannel::ShimStamp(_) | FocusChannel::PluginStamp)
    }
}

/// What only a native build of a source runs: a wasm build compiles the column
/// away, so its fn pointers never reach wasm.
#[cfg(feature = "native")]
#[derive(Debug)]
pub(crate) struct Native {
    /// The primary on-disk root [`crate::source::resolved_source_root`] reports.
    pub(crate) root: Option<fn() -> Option<std::path::PathBuf>>,
    /// The click-time lookup, asked before any stamp: the last process to stamp
    /// a session need not hold it.
    pub(crate) focus_probe: Option<FocusProbe>,
}

#[cfg(feature = "native")]
impl Native {
    pub(crate) const NONE: Self = Self {
        root: None,
        focus_probe: None,
    };
}

/// What only a native build reads of a source's transcripts: [`Transcript`]'s
/// half a wasm build compiles away.
#[cfg(feature = "native")]
#[derive(Debug, Clone, Copy)]
pub(crate) struct NativeTranscript {
    pub(crate) activity_recency: Option<ActivityRecency>,
    pub(crate) path_label: Option<PathLabel>,
    pub(crate) cwd_derive: Option<CwdDeriver>,
}

/// What a click on a live session goes to.
#[cfg(feature = "native")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FocusTarget {
    /// The process the click walks up from, to the app that shows the session.
    Process(i32),
    /// The link that opens the session in the app that hosts it.
    Link(SessionLink),
}

/// A URL with a checked id at its end, since a click opens whatever it is given.
#[cfg(feature = "native")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionLink(String);

#[cfg(feature = "native")]
impl SessionLink {
    /// `None` for an id that holds anything but ASCII letters, digits, `-` and `_`,
    /// which a URL gives no meaning of its own
    /// (<https://www.rfc-editor.org/rfc/rfc3986#section-2.3>).
    // Gated with its only caller: on Windows this would be dead code.
    #[cfg(unix)]
    pub(crate) fn new(base: &'static str, id: &str) -> Option<Self> {
        id.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            .then(|| Self(format!("{base}{id}")))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A source's click-time lookup: a point query against the CLI's live
/// state, never a transcript scan, riding the recycle-guarded probe, which is
/// why a transcript family's pid is never taken from the shim parent.
#[cfg(feature = "native")]
#[derive(Debug, Clone, Copy)]
pub struct FocusProbe {
    /// The paths the lookup reads in this environment, one per root; `Err`
    /// names why the layout hosts none.
    pub paths: fn() -> std::result::Result<Vec<std::path::PathBuf>, &'static str>,
    /// Whether a path is there as the lookup reads it (`Path::is_dir` or
    /// `Path::is_file`): a stray file where a dir belongs reads missing.
    pub present: fn(&std::path::Path) -> bool,
    /// What a click on the live session goes to, as `path` names it.
    pub target_for_session: fn(path: &std::path::Path, session_id: &str) -> Option<FocusTarget>,
}

/// The two source classes, type-isolated: the registry-driven demux and the
/// `daemon_sources()` sweep loop dispatch on this, so a 2nd daemon needs no
/// `handle_conn` edit and no new reducer arm.
#[derive(Debug)]
pub(crate) enum SourceKind {
    /// Produces `AgentEvent`s → `SceneState::agents` → a desk sprite.
    Agent {
        /// `None` = a HOOK-ONLY agent: the fixture harness then accepts a
        /// transcript-less, hook-payloads-only scenario for it.
        transcript: Option<Transcript>,
        /// `None` = a TRANSCRIPT-ONLY agent with no hook transport (no install
        /// target, the shim never fires for it). A non-daemon row must carry a
        /// transcript OR a hook — both `None` would decode nothing.
        hook: Option<HookDecoding>,
        caps: SourceCaps,
        /// Its tools' names and their arguments'.
        tools: &'static Tools,
        /// The focus-jump pid channel. Lives INSIDE `Agent` so a daemon can't
        /// carry one — a mascot isn't clickable.
        focus: FocusChannel,
    },
    /// Produces `DaemonPresenceUpdate`s → `SceneState::daemons` → a wandering
    /// mascot. It emits ZERO `AgentEvent`s: the `HookRouter` demux routes its
    /// payloads to the sibling channel via `presence_decoder`.
    Daemon {
        #[cfg_attr(
            not(any(feature = "native", feature = "harness")),
            expect(dead_code, reason = "only the hook demux and the recorder read it")
        )]
        presence_decoder: PresenceDecoder,
    },
}

impl SourceDescriptor {
    /// A `Daemon`-kind row renders a mascot, not a desk sprite.
    pub fn is_daemon(&self) -> bool {
        matches!(self.kind, SourceKind::Daemon { .. })
    }

    /// Whether pixtuoid hears it over the hook socket: an agent with a hook
    /// decoder, or a daemon, whose payloads ride the same socket.
    pub fn is_hook_bearing(&self) -> bool {
        self.hook().is_some() || self.is_daemon()
    }

    fn transcript(&self) -> Option<&Transcript> {
        match &self.kind {
            SourceKind::Agent { transcript, .. } => transcript.as_ref(),
            SourceKind::Daemon { .. } => None,
        }
    }

    /// The JSONL line decoder (`None` for a hook-only agent AND every daemon).
    pub fn line_decoder(&self) -> Option<LineDecoder> {
        self.transcript().map(|t| t.line_decoder)
    }

    /// The first-sight cwd extractor (`None` for a hook-only agent or a daemon).
    pub(crate) fn cwd_extractor(&self) -> Option<CwdExtractor> {
        self.transcript().map(|t| t.cwd_extractor)
    }

    /// The first-sight parent extractor (`None` without one).
    #[cfg(any(feature = "native", feature = "harness"))]
    pub(crate) fn parent_extractor(&self) -> Option<ParentExtractor> {
        self.transcript().and_then(|t| t.parent_extractor)
    }

    /// The transcript path→session-id derivation (`None` without a transcript).
    pub(crate) fn id_deriver(&self) -> Option<IdDeriver> {
        self.transcript().map(|t| t.id_from_path)
    }

    /// What each `.jsonl` file of this source's is by path (`None` without a
    /// transcript tree to walk).
    #[cfg(feature = "harness")]
    pub(crate) fn classifier(&self) -> Option<PathClassifier> {
        self.transcript().map(|t| t.classifier)
    }

    /// Which of those are transcripts by what they hold (`None` takes every one).
    #[cfg(feature = "harness")]
    pub(crate) fn head_filter(&self) -> Option<HeadFilter> {
        self.transcript().and_then(|t| t.head_filter)
    }

    /// The focus-jump pid channel (`Unsupported` for a daemon).
    pub fn focus_channel(&self) -> FocusChannel {
        match &self.kind {
            SourceKind::Agent { focus, .. } => *focus,
            SourceKind::Daemon { .. } => FocusChannel::Unsupported,
        }
    }

    /// Its click-time lookup, `None` in a non-unix build, whose every
    /// `target_for_session` finds nothing.
    #[cfg(feature = "native")]
    pub fn focus_probe(&self) -> Option<&FocusProbe> {
        self.native.focus_probe.as_ref().filter(|_| cfg!(unix))
    }

    /// The hook-decoding spec (`None` for a daemon and for a transcript-only
    /// agent). `decode_hook_payload` already defaults a missing spec.
    pub fn hook(&self) -> Option<&HookDecoding> {
        match &self.kind {
            SourceKind::Agent { hook, .. } => hook.as_ref(),
            SourceKind::Daemon { .. } => None,
        }
    }

    pub(crate) fn asks(&self, tool: &str) -> bool {
        self.tools()
            .is_some_and(|tools| tools.asking.contains(&tool))
    }

    /// Its [`Tools`] (`None` for a daemon, which runs none).
    pub(crate) fn tools(&self) -> Option<&'static Tools> {
        match &self.kind {
            SourceKind::Agent { tools, .. } => Some(tools),
            SourceKind::Daemon { .. } => None,
        }
    }

    /// Reducer capability flags — an INERT all-false default for a daemon.
    pub(crate) fn caps(&self) -> SourceCaps {
        match &self.kind {
            SourceKind::Agent { caps, .. } => *caps,
            SourceKind::Daemon { .. } => SourceCaps::INERT_DAEMON,
        }
    }

    /// The daemon's presence decoder (`None` for an agent source).
    #[cfg(any(feature = "native", feature = "harness"))]
    pub(crate) fn presence_decoder(&self) -> Option<PresenceDecoder> {
        match &self.kind {
            SourceKind::Daemon { presence_decoder } => Some(*presence_decoder),
            SourceKind::Agent { .. } => None,
        }
    }
}

pub const REGISTRY: &[SourceDescriptor] = &[
    claude_code::DESCRIPTOR,
    codex::DESCRIPTOR,
    antigravity::DESCRIPTOR,
    dsh::DESCRIPTOR,
    reasonix::DESCRIPTOR,
    codewhale::DESCRIPTOR,
    opencode::DESCRIPTOR,
    copilot::DESCRIPTOR,
    hermes::DESCRIPTOR,
    omp::DESCRIPTOR,
    openclaw::DESCRIPTOR,
    grok::DESCRIPTOR,
    kimi::DESCRIPTOR,
    jcode::DESCRIPTOR,
];

/// Linear scan — a handful of entries; a map would cost more ceremony than it
/// saves.
pub fn descriptor_for(name: &str) -> Option<&'static SourceDescriptor> {
    REGISTRY.iter().find(|d| d.name == name)
}

/// The version in a CLI's `--version` banner, or in a `verified_version`: the
/// first token, split on whitespace and `/`, shaped
/// `v?MAJOR.MINOR[.PATCH][-PRERELEASE]`.
/// One grammar for every CLI, so a banner whose wording changed between
/// releases still reads, and a parenthesized date or sha (`(2026.8.31)`,
/// `(e178c39)`) never does. A component's leading zeros drop (CalVer
/// `2026.09.18`), and a dot no digit follows ends the version (copilot's
/// `1.0.62.`).
pub fn parse_version(banner: &str) -> Option<semver::Version> {
    banner
        .split(|c: char| c.is_whitespace() || c == '/')
        .find_map(version_token)
}

fn version_token(token: &str) -> Option<semver::Version> {
    let token = token.strip_prefix(['v', 'V']).unwrap_or(token);
    let bytes = token.as_bytes();
    let mut end = 0;
    while end < bytes.len()
        && (bytes[end].is_ascii_digit()
            || (bytes[end] == b'.' && bytes.get(end + 1).is_some_and(u8::is_ascii_digit)))
    {
        end += 1;
    }
    let mut parts = token[..end].split('.').map(str::parse::<u64>);
    let major = parts.next()?.ok()?;
    let minor = parts.next()?.ok()?;
    let patch = parts.next().unwrap_or(Ok(0)).ok()?;
    if parts.next().is_some() {
        return None;
    }
    let mut version = semver::Version::new(major, minor, patch);
    let rest = &token[end..];
    if let Some(suffix) = rest.strip_prefix('-').map(identifiers) {
        version.pre = semver::Prerelease::new(suffix).ok()?;
    }
    Some(version)
}

/// The dot-separated identifiers `s` starts with: what a `-` suffix runs to
/// before punctuation that ends the token.
fn identifiers(s: &str) -> &str {
    let run = s
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '.' || c == '-'))
        .map_or(s, |end| &s[..end]);
    run.trim_end_matches(['.', '-'])
}

/// Every registered source's stable id, in `REGISTRY` order — THE roster
/// authority.
pub fn registered_source_names() -> impl Iterator<Item = &'static str> {
    REGISTRY.iter().map(|d| d.name)
}

/// The first-sight cwd extractor for the source being scanned: the walker calls
/// this with the source it is scanning, so one source's head shape is never
/// tried against another's transcript — a foreign-shaped line (a codex-style
/// `payload.cwd` inside a CC transcript) would otherwise be a cross-source false
/// positive on the identity-bearing cwd. Falls back to the shared top-level
/// `cwd` shape for a source with no row.
pub fn cwd_extractor_for(source: &str) -> CwdExtractor {
    descriptor_for(source)
        .and_then(|d| d.cwd_extractor())
        .unwrap_or(extract_top_level_cwd)
}

/// `source`'s first-sight parent extractor, if its transcripts name a parent.
#[cfg(any(feature = "native", feature = "harness"))]
pub(crate) fn parent_extractor_for(source: &str) -> Option<ParentExtractor> {
    descriptor_for(source).and_then(|d| d.parent_extractor())
}

/// `source`'s transcript row, `None` for a hook-only agent, a daemon or a name
/// with no row: a caller that fell back to some other row would read the wrong
/// CLI.
#[cfg(any(feature = "native", feature = "harness"))]
pub(crate) fn transcript_for(source: &str) -> Option<&'static Transcript> {
    descriptor_for(source)?.transcript()
}

/// What `source`'s own recency reader makes of a transcript `tail`; `Unknown` for
/// a source with none. Only under `harness`, so in a shipped build the watcher is the
/// field's one reader, and dropping it there is an unread-field warning.
#[cfg(all(feature = "native", feature = "harness"))]
pub fn tail_activity(source: &str, tail: &[u8]) -> TailActivity {
    transcript_for(source)
        .and_then(|row| row.native.activity_recency)
        .map_or(TailActivity::Unknown, |read| read(tail))
}

/// How this source keys a transcript path onto a session id. THE single
/// derivation: [`crate::source::jsonl::JsonlWatcher::new`] reads the same row
/// and the offline `harness::Drive` registers with it, so a driven transcript lands
/// on the SAME `AgentId` the watcher would have registered — key it any other
/// way and every JSONL event but a start is a silent no-op against an unknown
/// id. Falls back to the path-keyed default for an unregistered source name.
pub fn id_deriver_for(source: &str) -> IdDeriver {
    descriptor_for(source)
        .and_then(|d| d.id_deriver())
        .unwrap_or(default_id_from_path)
}

/// What each `.jsonl` file under this source's root is by path: an offline
/// driver that walks a tree must take the SAME files the watcher's row does, as
/// the same kind, or its census counts what production never reads. Every
/// path is a session for an unregistered source name.
#[cfg(feature = "harness")]
pub(crate) fn classifier_for(source: &str) -> PathClassifier {
    descriptor_for(source)
        .and_then(|d| d.classifier())
        .unwrap_or(crate::source::decoder::every_path_a_session)
}

/// The file this source writes beside its transcripts, which a driver reads as
/// the watcher does (`None` for one that writes none).
#[cfg(feature = "harness")]
pub(crate) fn meta_file_for(source: &str) -> Option<MetaFile> {
    transcript_for(source)?.meta_file
}

/// The content half of the same choice, for the same reason.
#[cfg(feature = "harness")]
pub(crate) fn head_filter_for(source: &str) -> Option<HeadFilter> {
    descriptor_for(source).and_then(|d| d.head_filter())
}

/// A daemon source's wire decoder: its payload → the sending INSTANCE's
/// identity plus its presence deltas. Handed to the `HookRouter` demux, which
/// therefore never learns what makes two instances of a daemon different.
pub(crate) type PresenceDecoder = fn(&HookObject) -> Result<crate::source::daemon::DecodedPresence>;

/// The daemon source stamped on a hook payload with its decoded presence, or
/// `None` for any other payload, which belongs to the agent arms.
#[cfg(any(feature = "native", feature = "harness"))]
pub(crate) fn presence_of(
    obj: &HookObject,
) -> Option<(&str, Result<crate::source::daemon::DecodedPresence>)> {
    let source = obj.get(crate::source::decoder::SOURCE_STAMP)?.as_str()?;
    let decode = descriptor_for(source)?.presence_decoder()?;
    Some((source, decode(obj)))
}

/// Every registered daemon source paired with its presence-decay profile, so
/// each daemon decays on its own TTL with no hardcoded name.
pub(crate) fn daemon_sources()
-> impl Iterator<Item = (&'static str, crate::source::daemon::PresenceTtl)> {
    REGISTRY
        .iter()
        .filter(|d| d.is_daemon())
        .map(|d| (d.name, crate::source::daemon::PresenceTtl::DEFAULT))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_banner_reads_as_its_first_version_shaped_token() {
        let version = |s: &str| parse_version(s).map(|v| v.to_string());
        for (banner, want) in [
            // Real banners, from the captures' provenance.
            ("2.1.278 (Claude Code)", Some("2.1.278")),
            ("codex-cli 0.155.1", Some("0.155.1")),
            ("0.135", Some("0.135.0")),
            ("omp/18.2.6", Some("18.2.6")),
            (
                "Hermes Agent v0.22.2 (2026.9.24) · stable · local d923a5eb487a",
                Some("0.22.2"),
            ),
            (
                "grok 2.0.21 (87734434fd21, public 1.0.112) [unified]",
                Some("2.0.21"),
            ),
            ("0.2.0-rc.2", Some("0.2.0-rc.2")),
            // copilot's, which no capture records: a dot no digit follows ends it.
            ("GitHub Copilot CLI 1.0.62.", Some("1.0.62")),
            // The FIRST version-shaped token, not the last or the highest.
            ("tool 1.2.3 built with 4.5.6", Some("1.2.3")),
            // A parenthesized date or sha is never the version, nor a bare major,
            // nor a fourth component semver has no place for.
            ("(2026.8.31)", None),
            ("2026", None),
            ("2.1.233.4", None),
            ("no version here", None),
            // A major no u64 holds is skipped for the next version-shaped token.
            ("99999999999999999999999.0 v1.2.3", Some("1.2.3")),
            // Punctuation closing the suffix is not an identifier.
            ("1.0.0-rc.", Some("1.0.0-rc")),
        ] {
            assert_eq!(version(banner).as_deref(), want, "{banner:?}");
        }
    }

    #[test]
    fn daemon_sources_yields_every_daemon_row() {
        let daemons: Vec<&'static str> = daemon_sources()
            .map(|(name, ttl)| {
                assert_eq!(
                    ttl.silence_ms,
                    crate::source::daemon::PresenceTtl::DEFAULT.silence_ms,
                    "{name} must carry the default decay profile"
                );
                name
            })
            .collect();
        assert_eq!(daemons, vec![crate::source::openclaw::SOURCE_NAME]);
    }

    #[test]
    fn every_descriptor_has_a_verified_version() {
        for d in REGISTRY {
            assert!(
                !d.verified_version.is_empty(),
                "source {:?} verified_version is empty — use \"unknown\", not \"\"",
                d.name
            );
        }
    }

    #[test]
    fn all_label_prefixes_are_unique() {
        use std::collections::HashSet;
        let set: HashSet<&str> = REGISTRY.iter().map(|d| d.label_prefix).collect();
        assert_eq!(
            set.len(),
            REGISTRY.len(),
            "duplicate label_prefix across sources — two CLIs would share one sprite prefix"
        );
    }

    /// The binary's focus dispatch reads no channel, so a `TranscriptProbe`
    /// source without a probe would silently never focus.
    #[cfg(all(feature = "native", unix))]
    #[test]
    fn every_transcript_probe_source_has_a_focus_probe() {
        for d in REGISTRY {
            if d.focus_channel() == FocusChannel::TranscriptProbe {
                assert!(
                    d.focus_probe().is_some(),
                    "{} is TranscriptProbe with no probe",
                    d.name
                );
            }
        }
    }

    #[test]
    fn registered_source_names_are_unique() {
        let names: Vec<&str> = registered_source_names().collect();
        let unique: std::collections::BTreeSet<&str> = names.iter().copied().collect();
        assert_eq!(
            names.len(),
            unique.len(),
            "duplicate source name in REGISTRY: {names:?}"
        );
    }

    #[test]
    fn descriptor_for_resolves_known_and_rejects_unknown() {
        assert_eq!(descriptor_for("codex").unwrap().label_prefix, "cx");
        assert!(descriptor_for("not-a-source").is_none());
    }

    #[test]
    fn id_deriver_for_returns_each_sources_own_transcript_key() {
        use std::path::Path;
        let cases: &[(&str, &str, &str)] = &[
            (
                claude_code::SOURCE_NAME,
                "/h/.claude/projects/-h-p/01000000-0000-7000-8000-0000000000cc.jsonl",
                "01000000-0000-7000-8000-0000000000cc",
            ),
            (
                codex::SOURCE_NAME,
                "/h/.codex/sessions/2026/05/29/rollout-2026-05-29T22-36-52-019e7762-9ded-7e33-be41-946ecf105bf4.jsonl",
                "019e7762-9ded-7e33-be41-946ecf105bf4",
            ),
            (
                copilot::SOURCE_NAME,
                "/h/.copilot/session-state/019e7762-9ded-7e33-be41-946ecf105bf4/events.jsonl",
                "019e7762-9ded-7e33-be41-946ecf105bf4",
            ),
            (
                grok::SOURCE_NAME,
                "/h/.grok/agent-host/projects/h-p/agent-transcripts/019e7762-9ded-7e33-be41-946ecf105bf4/019e7762-9ded-7e33-be41-946ecf105bf4.jsonl",
                "019e7762-9ded-7e33-be41-946ecf105bf4",
            ),
        ];
        for (source, path, want) in cases {
            assert_eq!(
                id_deriver_for(source)(Path::new(path)),
                *want,
                "{source}: the registry must derive this transcript's own session key"
            );
        }

        let ag = "/h/.gemini/antigravity-cli/brain/x/.system_generated/logs/transcript.jsonl";
        assert_eq!(id_deriver_for(antigravity::SOURCE_NAME)(Path::new(ag)), "x");
        assert_eq!(
            id_deriver_for("not-a-source")(Path::new(ag)),
            crate::id::normalize_path_key(ag),
        );
    }

    #[cfg(any(feature = "native", feature = "harness"))]
    #[test]
    fn classifier_for_takes_each_sources_own_files_as_what_they_are() {
        use crate::source::decoder::PathKind::{Ignored, Records, Session};
        use std::path::Path;
        let rows = [
            (
                claude_code::SOURCE_NAME,
                "/h/.claude/projects/-h-p/uuid/subagents/workflows/wf_1/journal.jsonl",
                Records,
            ),
            (
                claude_code::SOURCE_NAME,
                "/h/.claude/projects/-h-p/uuid/subagents/workflows/wf_1/agent-xyz.jsonl",
                Session,
            ),
            (
                antigravity::SOURCE_NAME,
                "/h/.gemini/antigravity-cli/brain/c1/.system_generated/logs/transcript_full.jsonl",
                Ignored,
            ),
            (
                antigravity::SOURCE_NAME,
                "/h/.gemini/antigravity-cli/brain/c1/.system_generated/logs/transcript.jsonl",
                Session,
            ),
            (
                grok::SOURCE_NAME,
                "/h/.grok/agent-host/projects/h-p/agent-transcripts/s1/subagents/c1/c1.jsonl",
                Ignored,
            ),
            (
                grok::SOURCE_NAME,
                "/h/.grok/agent-host/projects/h-p/agent-transcripts/s1/s1.jsonl",
                Session,
            ),
            (
                omp::SOURCE_NAME,
                "/h/.omp/agent/sessions/e/2026_0199/__advisor.jsonl",
                Ignored,
            ),
            (
                omp::SOURCE_NAME,
                "/h/.omp/agent/sessions/e/2026_0199/Reader/__advisor.reviewer.jsonl",
                Ignored,
            ),
            (
                omp::SOURCE_NAME,
                "/h/.omp/agent/sessions/e/2026_0199.jsonl",
                Session,
            ),
            (
                omp::SOURCE_NAME,
                "/h/.omp/agent/sessions/e/2026_0199/Reader.jsonl",
                Session,
            ),
            (
                codex::SOURCE_NAME,
                "/h/.codex/sessions/2026/05/29/rollout-x.jsonl",
                Session,
            ),
            (
                copilot::SOURCE_NAME,
                "/h/.copilot/session-state/019e/events.jsonl",
                Session,
            ),
            (
                copilot::SOURCE_NAME,
                "/h/.copilot/session-state/019e/events.1.jsonl",
                Ignored,
            ),
            ("not-a-source", "/anything.jsonl", Session),
        ];
        for (source, path, kind) in rows {
            assert_eq!(
                classifier_for(source)(Path::new(path)),
                kind,
                "{source}: {path}"
            );
        }
    }

    #[test]
    fn id_deriver_for_omp_keys_the_nested_stem_chain() {
        use std::path::Path;
        let child =
            Path::new("/h/.omp/agent/sessions/enc-cwd/2026-07-10T08-00-00-000Z_0199/Alpha.jsonl");
        assert_eq!(
            id_deriver_for(omp::SOURCE_NAME)(child),
            omp::omp_id_from_path(child),
        );
        assert!(
            id_deriver_for(omp::SOURCE_NAME)(child).contains("Alpha"),
            "the omp key must carry the subagent stem"
        );
    }

    #[test]
    fn cwd_extractor_for_dispatches_per_source_shapes() {
        use std::path::PathBuf;
        let top = serde_json::json!({ "cwd": "/repo/top" });
        let codex_shaped =
            serde_json::json!({ "type": "session_meta", "payload": { "cwd": "/repo/cx" } });
        let copilot_shaped = serde_json::json!({ "type": "session.start", "data": { "context": { "cwd": "/repo/cp" } } });

        let cc = cwd_extractor_for(claude_code::SOURCE_NAME);
        assert_eq!(cc(&top), Some(PathBuf::from("/repo/top")));
        assert_eq!(cc(&codex_shaped), None, "CC must ignore the codex shape");
        assert_eq!(
            cc(&copilot_shaped),
            None,
            "CC must ignore the copilot shape"
        );

        let cx = cwd_extractor_for(codex::SOURCE_NAME);
        assert_eq!(cx(&codex_shaped), Some(PathBuf::from("/repo/cx")));
        assert_eq!(cx(&top), None, "codex must ignore a top-level cwd");

        let cp = cwd_extractor_for(copilot::SOURCE_NAME);
        assert_eq!(cp(&copilot_shaped), Some(PathBuf::from("/repo/cp")));
        assert_eq!(
            cp(&codex_shaped),
            None,
            "copilot must ignore the codex shape"
        );

        let unknown = cwd_extractor_for("not-a-source");
        assert_eq!(
            unknown(&top),
            Some(PathBuf::from("/repo/top")),
            "unregistered sources keep the shared top-level default"
        );
    }

    #[test]
    fn short_idle_reap_fires_for_codex_dsh_grok_and_opencode_only() {
        for d in REGISTRY {
            assert_eq!(
                d.caps().short_idle_reap(),
                [
                    codex::SOURCE_NAME,
                    dsh::SOURCE_NAME,
                    grok::SOURCE_NAME,
                    opencode::SOURCE_NAME
                ]
                .contains(&d.name),
                "short_idle_reap mismatch for {:?}",
                d.name
            );
        }
    }

    #[test]
    fn daemon_accessors_are_inert() {
        let d = descriptor_for(openclaw::SOURCE_NAME).unwrap();
        assert!(d.is_daemon());
        assert!(d.line_decoder().is_none(), "a daemon has no JSONL watcher");
        assert!(
            d.hook().is_none(),
            "a daemon never reaches the shared agent arms"
        );
        assert!(
            !d.caps().short_idle_reap(),
            "INERT caps — a daemon reaps no AgentSlot"
        );
        assert!(
            d.presence_decoder().is_some(),
            "a daemon MUST carry a presence decoder"
        );
    }

    /// The hook socket carries a hooked agent's payloads and a daemon's, which
    /// has no hook decoding of its own.
    #[test]
    fn a_daemon_and_a_hooked_agent_are_hook_bearing_and_a_transcript_only_one_is_not() {
        let bearing = |name| descriptor_for(name).is_some_and(SourceDescriptor::is_hook_bearing);
        assert!(bearing(openclaw::SOURCE_NAME));
        assert!(bearing(crate::source::claude_code::SOURCE_NAME));
        assert!(!bearing(crate::source::copilot::SOURCE_NAME));
    }

    #[test]
    fn agent_has_a_decode_path_and_no_presence_decoder() {
        for d in REGISTRY.iter().filter(|d| !d.is_daemon()) {
            assert!(
                d.line_decoder().is_some() || d.hook().is_some(),
                "agent {:?} has no decode path (neither a transcript nor a hook)",
                d.name
            );
            assert!(
                d.presence_decoder().is_none(),
                "agent {:?} must have no presence decoder",
                d.name
            );
        }
    }

    #[test]
    fn every_daemon_source_has_a_presence_decoder_and_no_line_decoder() {
        for d in REGISTRY.iter().filter(|d| d.is_daemon()) {
            assert!(
                d.presence_decoder().is_some(),
                "daemon {:?} needs a presence decoder",
                d.name
            );
            assert!(
                d.line_decoder().is_none(),
                "daemon {:?} must not also be a transcript source",
                d.name
            );
        }
    }

    #[cfg(feature = "native")]
    #[test]
    fn tail_activity_answers_only_for_a_row_with_a_reader() {
        let tail = b"{\"type\":\"assistant\",\"timestamp\":\"2026-08-02T05:56:43.894Z\"}\n";
        assert!(matches!(
            tail_activity(claude_code::SOURCE_NAME, tail),
            TailActivity::At(_)
        ));
        assert_eq!(
            tail_activity(codex::SOURCE_NAME, tail),
            TailActivity::Unknown
        );
        assert_eq!(tail_activity("not-a-source", tail), TailActivity::Unknown);
    }

    use proptest::prelude::*;

    /// A depth-capped arbitrary `serde_json::Value` (leaf | array | object) plus
    /// a "JSON re-encoded as a string" arm, so a string can itself carry nested
    /// JSON — the shape codewhale's `tool_args` parse consumes
    /// (`codewhale/fixtures/tool-run-hermetic`). The
    /// bounds stay shallow because the decoders do flat `.get("a").get("b")`
    /// chains, never deep recursion.
    fn arb_json() -> impl Strategy<Value = serde_json::Value> {
        use serde_json::Value;
        let leaf = prop_oneof![
            Just(Value::Null),
            any::<bool>().prop_map(Value::from),
            any::<i64>().prop_map(Value::from),
            any::<f64>()
                .prop_filter("finite", |x| x.is_finite())
                .prop_map(Value::from),
            ".*".prop_map(Value::from),
        ];
        leaf.prop_recursive(4, 64, 8, |inner| {
            prop_oneof![
                proptest::collection::vec(inner.clone(), 0..8).prop_map(Value::Array),
                proptest::collection::hash_map(".*", inner.clone(), 0..8)
                    .prop_map(|m| Value::Object(m.into_iter().collect())),
                inner.prop_map(|v| Value::String(v.to_string())),
            ]
        })
    }

    proptest! {
        // Iterated from REGISTRY, so a new source is covered with no test edit.
        #[test]
        fn every_line_decoder_never_panics_on_arbitrary_json(v in arb_json()) {
            for d in REGISTRY {
                if let Some(decode) = d.line_decoder() {
                    let _ = decode("/fixture/session.jsonl", d.name, v.clone());
                }
                if let Some(extract) = d.cwd_extractor() {
                    let _ = extract(&v);
                }
            }
        }

        #[test]
        fn every_hook_and_presence_decoder_never_panics(v in arb_json()) {
            for d in REGISTRY {
                if d.hook().is_some() && v.is_object() {
                    let _ = crate::source::decoder::test_decode(d.name, &v);
                }
                if let (Some(presence), Some(obj)) = (d.presence_decoder(), v.as_object()) {
                    let _ = presence(obj);
                }
            }
            let _ = crate::source::decoder::decode_hook_payload(v.clone());
        }
    }

    /// Runs `check` on each row's name and declared [`SourceDescriptor::home_env`],
    /// with the home pinned and the profile vars unset so nothing outranks an
    /// override, and asserts it returns no failure.
    #[cfg(feature = "native")]
    fn check_declared_home_envs(
        check: impl FnOnce(Vec<(&'static str, &'static str)>) -> Vec<String>,
    ) {
        let declared: Vec<_> = REGISTRY
            .iter()
            .filter_map(|d| d.home_env.map(|v| (d.name, v)))
            .collect();
        assert!(
            declared.len() >= 6,
            "a floor, so an emptied column can't make this pass vacuously: {declared:?}"
        );

        // A named profile derives its own agent dir and IGNORES the override
        // (`omp::resolve_omp_agent_dir_parts`), so an exported OMP_PROFILE/PI_PROFILE
        // reds this gate blaming the resolver. Scrub them. omp ignores it with no home too.
        let home = tempfile::tempdir().expect("tempdir");
        let vars = [
            ("OMP_PROFILE", None),
            ("PI_PROFILE", None),
            ("HOME", Some(home.path().as_os_str())),
            ("USERPROFILE", Some(home.path().as_os_str())),
        ];
        let failures = temp_env::with_vars(vars, || check(declared));
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    /// A declared var is only worth a column if it REACHES the root production
    /// watches — a source could read it in the installer and not the watcher.
    #[cfg(feature = "native")]
    #[test]
    fn every_declared_home_env_actually_moves_that_sources_root() {
        check_declared_home_envs(|declared| {
            // Collect rather than assert in-loop, so one run names every source
            // that fails.
            let mut failures: Vec<String> = Vec::new();
            for (name, var) in declared {
                // A REAL dir: upstream `find_codex_home` gates `CODEX_HOME` on the path
                // existing, so a bare string names no home
                // (https://github.com/openai/codex/blob/rust-v0.172.0/codex-rs/utils/home-dir/src/lib.rs#L24-L35).
                let tmp = tempfile::tempdir().expect("tempdir");
                let root_env = tmp.path().to_path_buf();
                let resolved = temp_env::with_var(var, Some(&root_env), || {
                    crate::source::resolved_source_root(name)
                });

                match resolved {
                    None => failures.push(format!(
                        "{name} declares home_env={var} but its `Native::root` is None — set \
                     one, or the declaration is unproven"
                    )),
                    Some(r) if !r.starts_with(&root_env) => failures.push(format!(
                        "{name}: ${var}={} did not reach the resolved root {} — the override is \
                     declared but does not actually relocate anything",
                        root_env.display(),
                        r.display(),
                    )),
                    Some(_) => {}
                }
            }
            failures
        });
    }

    #[cfg(feature = "native")]
    #[test]
    fn every_declared_home_env_warns_when_relative() {
        check_declared_home_envs(|declared| {
            let warns = |(name, var): &(&str, &str)| {
                let logs = crate::test_capture::capture_logs(|| {
                    temp_env::with_var(var, Some("rel/home"), || {
                        crate::source::resolved_source_root(name)
                    });
                });
                logs.contains(var) && logs.contains("rel/home")
            };
            (declared.iter().filter(|row| !warns(row)))
                .map(|(name, var)| format!("{name}: a relative ${var} warned of nothing"))
                .collect()
        });
    }

    /// An override steers its root only while set: pointed at `tmp` the root is
    /// under `tmp`, and unset it is under the home, not `tmp` — else
    /// `starts_with` above could pass for an unrelated reason.
    #[cfg(feature = "native")]
    #[test]
    fn a_source_root_does_not_wander_into_an_unset_overrides_directory() {
        let home = tempfile::tempdir().expect("tempdir");
        let tmp = tempfile::tempdir().expect("tempdir");
        let pinned = [
            ("HOME", Some(home.path().as_os_str())),
            ("USERPROFILE", Some(home.path().as_os_str())),
        ];
        temp_env::with_vars(pinned, || {
            for (name, var) in [
                ("claude-code", "CLAUDE_CONFIG_DIR"),
                ("copilot", "COPILOT_HOME"),
            ] {
                let root = |value: Option<&std::path::Path>| {
                    temp_env::with_var(var, value, || crate::source::resolved_source_root(name))
                        .expect("a root")
                };
                let steered = root(Some(tmp.path()));
                assert!(
                    steered.starts_with(tmp.path()),
                    "{name}: ${var} did not steer the root, got {}",
                    steered.display()
                );
                let unset = root(None);
                assert!(
                    !unset.starts_with(tmp.path()) && unset.starts_with(home.path()),
                    "{name}: with ${var} unset the root is {}, not under the home",
                    unset.display()
                );
            }
        });
    }
}
