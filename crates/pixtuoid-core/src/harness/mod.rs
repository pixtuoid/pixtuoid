//! ONE offline driver for the owner's contract: *transcripts in → "did we
//! parse it AND would the UI show it" out.*
//!
//! ```text
//!   raw line → JSON → the registry's decoder → a real Reducer → SceneState
//! ```
//!
//! Whether the resulting scene would PAINT is the render layer's question,
//! asked one crate up; this half stops at the state the painter reads.
//!
//! Two things here are load-bearing rather than incidental:
//!
//! 1. **Registration comes from the WATCHER, not the decoder.** A JSONL event but a
//!    start is a documented no-op for an unknown id, so a transcript that
//!    decodes to no start makes no slot however well it decodes.
//!    [`crate::harness::Drive::registering`] stands in for `emit_registration`,
//!    through `Sight::registers`, the head scan and `first_sight_start` from
//!    the SAME registry row. The seed-at-EOF decision (`should_seed_at_eof`)
//!    and a claim's `LabelHint` stay out, as does every reader in the
//!    registry's native-only `NativeTranscript` column (the title, the label, a
//!    path-derived cwd, and the tail-activity reader whose sidecar-only verdict
//!    vetoes a registration), which a wasm-clean build lacks.
//! 2. **Transport is load-bearing** (the reducer reads it,
//!    [`Transport`](crate::Transport) says for what), so it is not a free
//!    parameter.

use std::borrow::Borrow;
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use serde_json::Value;

use crate::source::DEFAULT_POLL_INTERVAL;
use crate::source::daemon::{PresenceMsg, apply_presence};
use crate::source::decoder::{
    DecodeError, HEAD_BYTES, LineDecoder, MetaFile, PathKind, decode_hook_payload, display_safe,
};
use crate::source::first_sight::{
    Life, Registration, Sight, each_life, extract_head_fields, first_sight_start, holds_life,
    last_life, past_registration, transcript_session,
};
use crate::source::registry;
use crate::state::{ActivityState, SceneState, ToolKind, ToolUse};
use crate::{AgentEvent, AgentId, Reducer, Transport};

mod captures;
pub mod fuzz;
pub mod hermetic;
pub mod host;
pub mod merge;
pub mod plan;
pub mod provenance;
pub mod reads;
#[cfg(feature = "native")]
pub mod tap;

#[cfg(feature = "native")]
pub use captures::outlived;
pub(crate) use captures::source_home;
pub use captures::{
    BOOT, CAPTURE_NOTE, CAPTURE_RECORD, CORPUS_REFUSAL, Canonical, Capture, CaptureRecord,
    DRIVER_COPY, DRIVER_DIR_ENV, EVENTLESS_TRANSCRIPTS, GAVE_UP_NOTE, HOOK_PAYLOADS, NOTE_FILE,
    OUTSIDE_CONFORMANCE, PROVENANCE, ProcessExit, SecondTurn, ServerStop, assert_skipped_eventless,
    canonical_capture, capture_base, capture_files_under, capture_root, capture_sandbox,
    capture_workspace, capture_workspace_tail, captures, detect_parent_id, files_under,
    fixtures_dir, is_session_path, jsonl_files_under, meta_file_of, required_version_probe,
    slashed_under, transcript_in, transcripts_in, unclaimed, version_answer, wait_until,
    watched_under, wire_units,
};

/// The committed corpus: every recorded capture, fixture and hermetic script.
pub fn sources_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/sources")
}

/// The root a test's socket directory goes under. A unix socket's path must
/// fit `sun_path`, and TMPDIR may sit too deep for that (a nested sandbox),
/// so unix takes `/tmp`; a Windows pipe fits under any root.
pub fn socket_root() -> PathBuf {
    if cfg!(unix) {
        PathBuf::from("/tmp")
    } else {
        std::env::temp_dir()
    }
}

/// A registered id as the modules for its CLI spell it (`claude-code` →
/// `claude_code`): its decoder, its profile, its test module and their dirs.
pub fn module_of(source: &str) -> String {
    source.replace('-', "_")
}

/// The registered id a module name spells, the inverse of [`module_of`].
pub(crate) fn source_of(module: &str) -> String {
    module.replace('_', "-")
}

/// The `T` the JSON file at `path` holds.
///
/// # Errors
///
/// The file cannot be read or holds no `T`, either naming `path`.
pub fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> std::io::Result<T> {
    let text = std::fs::read_to_string(path).map_err(|e| naming(path, e.kind(), &e))?;
    serde_json::from_str(&text).map_err(|e| naming(path, std::io::ErrorKind::InvalidData, &e))
}

/// `e`, of `kind`, naming `path`, which std's fs errors leave out
/// (<https://github.com/andrewhickman/fs-err/blob/754bfb24166f91aca6fa60007e10dc0d91734489/README.md#error-messages>).
fn naming(path: &Path, kind: std::io::ErrorKind, e: &dyn std::fmt::Display) -> std::io::Error {
    std::io::Error::new(kind, format!("{}: {e}", path.display()))
}

/// A lifecycle CLASS a driven wire pushed the slot through — asserted as
/// reached-at-some-point, never as the terminal state.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Reach {
    /// A tool call is in flight.
    Running,
    /// A turn is open, showing no item.
    RunningNoItem,
    /// Blocked on a permission/input prompt.
    RequiresAction,
    /// A subagent dispatch is in flight.
    Delegating,
}

/// One line the pipeline could not carry, identified by position and SHAPE.
///
/// Never by content: a real hook payload carries the user's prompts, code and
/// paths, and these render on a terminal.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct LineFailure {
    /// 1-based index among the non-blank lines driven.
    pub(crate) line: usize,
    /// `type="…" keys=[…]` — structure only.
    pub(crate) shape: String,
    /// The decoder's own error.
    pub(crate) message: String,
}

impl std::fmt::Display for LineFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "line {}: {}: {}", self.line, self.shape, self.message)
    }
}

/// Everything the pipeline observed.
#[derive(Debug, Clone, PartialEq)]
pub struct Driven {
    /// The folded scene — what a painter would observe.
    pub scene: SceneState,
    /// Every event folded for the reads fed, in order: each life's decoded
    /// events. Where the drive is [`Drive::registering`], a registration leads each
    /// life `Sight::registers` admits, `past_registration` drops what the watcher
    /// would, and what the transcript's meta file holds comes after the read.
    pub events: Vec<AgentEvent>,
    /// Every daemon payload's presence deltas, which [`Fold::feed`] merges
    /// into `scene` on their own channel, never through the reducer.
    pub presence: Vec<PresenceMsg>,
    /// The index in `events` of each `Delivered::Registration`. A census reports
    /// [`Self::wire_events`]: a registration's start registers a slot
    /// unconditionally, so counting it scores garbage 1/1.
    pub(crate) registrations: Vec<usize>,
    /// Non-blank lines driven (blank lines are skipped, not counted).
    pub lines: usize,
    /// Lines the watcher skips too, outside the decoder contract: not UTF-8, or
    /// not JSON.
    pub unparseable: usize,
    /// Hook lines the dispatcher or a daemon's presence decoder refused. A refusal
    /// of bytes the source itself wrote is drift in our decoder.
    pub(crate) decode_errors: Vec<LineFailure>,
    /// Each slot's lifecycle classes, as each was first reached: the one record
    /// [`Self::reached`] unions.
    pub reaches: Vec<(AgentId, Reach)>,
    /// How many times a slot went RequiresAction, which [`Self::reaches`]
    /// records once.
    pub(crate) waits: usize,
    /// The drift breadcrumbs the decode and fold logged, each as its fields: a
    /// field whose only use is the breadcrumb its absence logs is still read.
    pub(crate) breadcrumbs: Vec<String>,
}

impl Driven {
    /// Nothing driven yet, on [`DRIVEN_DESKS`].
    fn empty() -> Self {
        Self {
            scene: SceneState::uniform(DRIVEN_DESKS),
            events: Vec::new(),
            presence: Vec::new(),
            registrations: Vec::new(),
            lines: 0,
            unparseable: 0,
            decode_errors: Vec::new(),
            reaches: Vec::new(),
            waits: 0,
            breadcrumbs: Vec::new(),
        }
    }

    /// The classes any slot passed through, in first-reached order.
    pub fn reached(&self) -> Vec<Reach> {
        let mut out = Vec::new();
        for &(_, class) in &self.reaches {
            if !out.contains(&class) {
                out.push(class);
            }
        }
        out
    }

    /// Slots the fold registered — "did the wire reach the scene at all".
    pub fn registered(&self) -> usize {
        self.scene.agents.len()
    }

    /// The first session the events start with no parent: the run's root.
    pub fn root(&self) -> Option<AgentId> {
        self.events.iter().find_map(|e| match e {
            AgentEvent::SessionStart {
                agent_id,
                parent_id: None,
                ..
            } => Some(*agent_id),
            _ => None,
        })
    }

    /// The first session the events start under a parent, and that parent.
    pub fn linked_child(&self) -> Option<(AgentId, AgentId)> {
        self.events.iter().find_map(|e| match e {
            AgentEvent::SessionStart {
                agent_id,
                parent_id: Some(parent),
                ..
            } => Some((*agent_id, *parent)),
            _ => None,
        })
    }

    /// How many of [`Self::events`] are not registrations: the honest
    /// numerator for any census.
    pub fn wire_events(&self) -> usize {
        self.events.len() - self.registrations.len()
    }

    /// The events [`Self::wire_events`] counts, in order.
    pub(crate) fn into_wire(self) -> impl Iterator<Item = AgentEvent> {
        let registrations = self.registrations;
        (self.events.into_iter().enumerate())
            .filter(move |(at, _)| registrations.binary_search(at).is_err())
            .map(|(_, event)| event)
    }

    /// Assert bytes WE control drove cleanly. Not for unbounded bytes (the
    /// corpus shell reports the same counts instead).
    ///
    /// # Panics
    ///
    /// If a line was not valid JSON or the decoder returned `Err`.
    pub fn assert_clean(&self, what: &str) {
        assert_eq!(
            self.unparseable, 0,
            "{what}: {} line(s) are not valid JSON",
            self.unparseable
        );
        assert!(
            self.decode_errors.is_empty(),
            "{what}: decode error(s): {:?}",
            self.decode_errors
        );
    }
}

/// The instant [`Drive::lines`] and [`Drive::body`] fold at: with one instant
/// for every event, no sweep's elapsed-time threshold can fire mid-drive and reap
/// a slot the caller is about to assert on.
const DEFAULT_NOW_EPOCH_SECS: u64 = 1_800_000_000;

fn default_now() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(DEFAULT_NOW_EPOCH_SECS)
}

/// How far past `now` the cascade tick runs: past a deferred b1 cascade's
/// grace, so it fires, and inside the exit grace, so a wire carrying its own
/// `SessionEnd` still leaves the slot to observe.
const CASCADE_TICK: Duration = Duration::from_secs(3);
const _: () = assert!(
    crate::state::reducer::B1_CASCADE_GRACE.as_nanos() < CASCADE_TICK.as_nanos()
        && CASCADE_TICK.as_nanos() < crate::state::reducer::EXIT_GRACE_WINDOW.as_nanos()
);

/// PER-FLOOR desk capacity for the driven scene. Registration past the TOTAL is
/// kept unseated: in the scene but drawn on no floor, so `wire_to_pixels` would
/// measure no pixels for it.
///
/// SECOND consumer, in another crate: `wire_to_pixels` shapes its EMPTY pixel
/// baseline with this same value, so changing it moves that test's measured
/// delta.
pub const DRIVEN_DESKS: usize = 64;

/// [`Drive::first_sight`]'s working directory when its head names none. Production then
/// derives one from the path (`cwd_derive`, native-only) or leaves it empty, and
/// an empty cwd registers the reducer's unknown-cwd ghost, which is not what any
/// driver wants to observe.
const STAND_IN_CWD: &str = "/pixtuoid/harness";

/// One line of wire bytes the harness reads (a capture's, via
/// [`Self::read_recorded`]) or makes, the only line [`Drive::lines`],
/// [`Fold::feed`] and [`Drive::merges`] take: a composed fixture pins its author's belief
/// about the wire, not the wire (`tests/sources/README.md`), so one fails to
/// compile,
///
/// ```compile_fail,E0277
/// let drive = pixtuoid_core::harness::Drive::hooks();
/// drive.lines([r#"{"hook_event_name":"SessionStart"}"#]);
/// ```
///
/// where a recorded one does, so a rename can't leave the block above failing
/// for another reason:
///
/// ```no_run
/// # fn main() -> std::io::Result<()> {
/// use pixtuoid_core::harness::{Drive, WireLine};
/// let lines = WireLine::read_recorded(std::path::Path::new("hook-payloads.jsonl"))?;
/// Drive::hooks().lines(&lines);
/// # Ok(())
/// # }
/// ```
///
/// Outside the harness only [`Self::read_recorded`] and the recorder's
/// `tap::Tap` make one:
///
/// ```compile_fail,E0624
/// pixtuoid_core::harness::WireLine::unchecked("{}".to_owned());
/// ```
#[derive(Clone, Debug)]
pub struct WireLine {
    line: String,
    vouch: Vouch,
}

impl WireLine {
    /// The units of `file`, a committed capture's, as its pipeline frames them
    /// ([`wire_units`]).
    ///
    /// # Errors
    ///
    /// If `file` cannot be read, is not UTF-8, or is none of a recorded
    /// capture's own files.
    pub fn read_recorded(file: &Path) -> std::io::Result<Vec<Self>> {
        recorded_lines(&sources_root(), file)
    }

    /// A line the harness itself vouches for: a hermetic run's, the tap's, a
    /// fuzz input's, a strip probe's, or a rule test's of the harness itself.
    pub(in crate::harness) fn unchecked(line: String) -> Self {
        Self {
            line,
            vouch: Vouch::Unchecked,
        }
    }

    /// Its text.
    pub fn as_str(&self) -> &str {
        &self.line
    }
}

impl AsRef<str> for WireLine {
    fn as_ref(&self) -> &str {
        &self.line
    }
}

/// A file of wire bytes the harness reads (a capture's, this host's
/// `LocalCorpus`) or makes, the only bytes [`Fold::feed_body`] takes, which it
/// cuts as the watcher cuts a read.
#[derive(Clone, Debug)]
pub struct WireBody {
    bytes: Vec<u8>,
    vouch: Vouch,
}

impl WireBody {
    /// The bytes of `file`, a committed capture's.
    ///
    /// # Errors
    ///
    /// If `file` cannot be read or is none of a recorded capture's own files.
    pub fn read_recorded(file: &Path) -> std::io::Result<Self> {
        let (capture, _, bytes) = recorded_bytes(&sources_root(), file)?;
        Ok(Self {
            bytes,
            vouch: Vouch::Capture(capture.dir.into()),
        })
    }

    /// Bytes the harness itself vouches for, as [`WireLine::unchecked`], or a
    /// host's local corpus (`LocalCorpus`).
    pub(in crate::harness) fn unchecked(bytes: Vec<u8>) -> Self {
        Self {
            bytes,
            vouch: Vouch::Unchecked,
        }
    }

    /// Its bytes.
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }
}

/// This host's local corpus of a source: the transcripts its watcher reads
/// under the root the host resolves for it. No provenance vouches for them, so
/// only [`Self::of`] names one, and no path argument reaches it.
#[cfg(feature = "native")]
#[derive(Debug)]
pub struct LocalCorpus {
    root: PathBuf,
    files: Vec<PathBuf>,
}

#[cfg(feature = "native")]
impl LocalCorpus {
    /// `source`'s, its transcripts sorted; `None` when the host resolves no
    /// root for it.
    pub fn of(source: &str) -> Option<Self> {
        let root = crate::source::resolved_source_root(source)?;
        let mut files = captures::transcripts_under(source, &root);
        files.sort();
        Some(Self { root, files })
    }

    /// The root its transcripts lie under.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Its transcripts.
    pub fn files(&self) -> &[PathBuf] {
        &self.files
    }

    /// Each transcript with its bytes, read as the iteration reaches it.
    pub fn read(&self) -> impl Iterator<Item = (&Path, std::io::Result<WireBody>)> {
        (self.files.iter()).map(|f| (f.as_path(), std::fs::read(f).map(WireBody::unchecked)))
    }
}

/// What vouches for wire bytes, and so for the meta file a [`Fold`] reads
/// beside their transcript.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Vouch {
    /// The committed capture at this canonical dir, whose provenance covers
    /// only its own files.
    Capture(Arc<Path>),
    /// The bytes' origin alone: a run, the tap, a fuzz input, a probe, a rule
    /// test, or a host's local corpus.
    Unchecked,
}

/// `file`'s units, a recorded capture's, framed by its source as the file
/// that capture lists, whatever link `file` reaches it through.
fn recorded_lines(root: &Path, file: &Path) -> std::io::Result<Vec<WireLine>> {
    let (capture, listed, bytes) = recorded_bytes(root, file)?;
    let text =
        String::from_utf8(bytes).map_err(|e| naming(file, std::io::ErrorKind::InvalidData, &e))?;
    let dir = Arc::<Path>::from(capture.dir.as_path());
    Ok((wire_units(&capture.source, &listed, &text).into_iter())
        .map(|unit| WireLine {
            line: unit.to_owned(),
            vouch: Vouch::Capture(Arc::clone(&dir)),
        })
        .collect())
}

/// `file`'s bytes, read whole at the path the capture that owns it lists
/// ([`recorded_capture`]), with that capture and path.
fn recorded_bytes(root: &Path, file: &Path) -> std::io::Result<(Capture, PathBuf, Vec<u8>)> {
    let (capture, listed) = recorded_capture(root, file)?;
    let bytes = std::fs::read(&listed).map_err(|e| naming(file, e.kind(), &e))?;
    Ok((capture, listed, bytes))
}

/// The capture under `root` that owns `file`, one [`captures()`] lists whose
/// provenance parses, and the path it lists `file` at ([`Capture::files`]):
/// any other file is no recording. Canonical, so no link or `..` reaches out
/// of one.
fn recorded_capture(root: &Path, file: &Path) -> std::io::Result<(Capture, PathBuf)> {
    let resolve = |path: &Path| path.canonicalize().map_err(|e| naming(path, e.kind(), &e));
    let (root, canonical) = (resolve(root)?, resolve(file)?);
    let refused = |why: String| naming(file, std::io::ErrorKind::InvalidInput, &why);
    let Some(capture) = captures(&root)
        .into_iter()
        .find(|c| canonical.starts_with(&c.dir))
    else {
        return Err(refused(format!("in no capture under {}", root.display())));
    };
    provenance::Provenance::read(&capture.provenance_path())
        .map_err(|e| naming(file, e.kind(), &e))?;
    if !capture.files().contains(&canonical) {
        return Err(refused(format!(
            "none of {}'s files",
            capture.dir.display()
        )));
    }
    Ok((capture, canonical))
}

/// The capture that owns the meta file at `file` and the path it lists it at
/// ([`recorded_capture`]), or `None` where no file is there, as the watcher's
/// open finds none (`ENOENT`,
/// <https://pubs.opengroup.org/onlinepubs/9799919799/functions/open.html#tag_17_372_05>):
/// no other refusal reads as absent.
fn recorded_meta_file(root: &Path, file: &Path) -> std::io::Result<Option<(Capture, PathBuf)>> {
    if matches!(file.try_exists(), Ok(false)) {
        return Ok(None);
    }
    recorded_capture(root, file).map(Some)
}

/// The decode-and-fold pipeline for one source's bytes.
#[derive(Debug)]
pub struct Drive {
    transport: Transport,
    decode: Decode,
    registering: bool,
}

/// What a [`Drive`]'s file is, which decides what reads of it the strip
/// probes and how its lines frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    /// Hook payloads, one per line, each with the shim's stamps.
    Hooks,
    /// A transcript its classifier doesn't call `PathKind::Records`: a drive
    /// doesn't consult `PathKind::Ignored`, so it is handed a capture's files
    /// ([`capture_files_under`]).
    Session,
    /// A file the classifier calls `PathKind::Records`.
    Records,
    /// A transcript's meta file: one value, written with no line end.
    MetaFile,
}

/// Private so the decoder↔transport pairing stays a constructor's job, never a
/// caller's.
#[derive(Debug)]
enum Decode {
    Transcript {
        decode: LineDecoder,
        source: String,
        logical: String,
        /// Its file is records ([`PathKind::Records`]), which name no agent
        /// of their own, so no read of it registers or judges one.
        records: bool,
    },
    /// Carries NO source: `decode_hook_payload` routes on the payload's own
    /// `_pixtuoid_source` stamp, so a source passed in here would be inert at
    /// best and a lie at worst.
    Hooks,
    /// A transcript's meta file, decoded for that transcript.
    MetaFile {
        decode: fn(&str, &str, &Value) -> Vec<AgentEvent>,
        source: String,
        transcript: String,
    },
}

impl Decode {
    /// A line's events, counted in `d`: blank, `None` uncounted; not JSON or
    /// refused by the decoder, `None` counted as such; a daemon's, `None` with its
    /// presence in `d`. `parsed` reads the line before the decoder takes it.
    fn line(
        &self,
        line: Option<&str>,
        d: &mut Driven,
        parsed: impl FnOnce(&Value),
    ) -> Option<Vec<AgentEvent>> {
        if line.is_some_and(|l| l.trim().is_empty()) {
            return None;
        }
        d.lines += 1;
        let Some((line, Ok(v))) = line.map(|l| (l, serde_json::from_str::<Value>(l))) else {
            d.unparseable += 1;
            return None;
        };
        parsed(&v);
        let refused = |d: &mut Driven, e: DecodeError| {
            d.decode_errors.push(LineFailure {
                line: d.lines,
                shape: shape_of(line),
                message: e.to_string(),
            });
        };
        match self {
            Self::Transcript {
                decode,
                source,
                logical,
                ..
            } => Some(decode(logical, source, v)),
            Self::MetaFile {
                decode,
                source,
                transcript,
            } => Some(decode(transcript, source, &v)),
            Self::Hooks => {
                if let Some((source, presence)) = v.as_object().and_then(registry::presence_of) {
                    match presence {
                        Ok(decoded) => d.presence.extend(decoded.into_msgs(source)),
                        Err(e) => refused(d, e),
                    }
                    return None;
                }
                match decode_hook_payload(v) {
                    Ok(events) => Some(events),
                    Err(e) => {
                        refused(d, e);
                        None
                    }
                }
            }
        }
    }
}

impl Drive {
    /// [`Drive::transcript`] over the transcript at `path`.
    pub fn transcript_at(source: &str, path: &Path) -> Option<Self> {
        Self::transcript(source, &path.to_string_lossy())
    }

    /// The drive for a capture's `file` of `source`'s: its hook payloads, a
    /// transcript's meta file, or a transcript; `None` only for a source with
    /// no line decoder.
    pub(crate) fn for_file(source: &str, file: &Path) -> Option<Self> {
        if reads::is_hook_payloads(file) {
            Some(Self::hooks())
        } else {
            Self::meta_file_at(source, file).or_else(|| Self::transcript_at(source, file))
        }
    }

    /// Drive a transcript's lines through `source`'s own `LineDecoder` on
    /// `Transport::Jsonl`, keyed on `logical` normalized as the watcher
    /// normalizes a transcript path: the ONE key the decoder and the first sight
    /// both read, as `walk_jsonl` hands the decoder and the id deriver one.
    ///
    /// `None` when the source is hook-only, a daemon, or unregistered: a caller
    /// that silently fell back to some other decoder would census the wrong one.
    pub fn transcript(source: &str, logical: &str) -> Option<Self> {
        Self::keyed(source, &crate::id::normalize_path_key(logical))
    }

    /// [`Drive::transcript`] on a `key` already normalized, so a test can
    /// normalize it as another host does.
    fn keyed(source: &str, key: &str) -> Option<Self> {
        let decode = registry::descriptor_for(source)?.line_decoder()?;
        Some(Self {
            transport: Transport::Jsonl,
            decode: Decode::Transcript {
                decode,
                source: source.to_string(),
                logical: key.to_string(),
                records: registry::classifier_for(source)(Path::new(key)) == PathKind::Records,
            },
            registering: false,
        })
    }

    /// Drive a transcript's meta file at `path` through its source's
    /// meta file decoder, on `Transport::Jsonl`, as the watcher reads it for its
    /// transcript; `None` for a file that is no meta file of `source`'s.
    pub(crate) fn meta_file_at(source: &str, path: &Path) -> Option<Self> {
        let meta_file = registry::meta_file_for(source)?;
        let transcript = meta_file.transcript_of(path)?;
        Some(Self {
            transport: Transport::Jsonl,
            decode: Decode::MetaFile {
                decode: meta_file.decode,
                source: source.to_string(),
                transcript: crate::id::normalize_path_key(&transcript.to_string_lossy()),
            },
            registering: false,
        })
    }

    /// What its file is.
    pub fn kind(&self) -> FileKind {
        match self.decode {
            Decode::Hooks => FileKind::Hooks,
            Decode::Transcript { records: false, .. } => FileKind::Session,
            Decode::Transcript { records: true, .. } => FileKind::Records,
            Decode::MetaFile { .. } => FileKind::MetaFile,
        }
    }

    /// Drive hook payloads through the shared `decode_hook_payload` on
    /// `Transport::Hook`, a daemon's through its presence decoder instead. Takes NO
    /// source: the dispatcher routes by the payload's own `_pixtuoid_source`
    /// stamp.
    ///
    /// There is no first sight here by construction: a hook that may register
    /// carries its identity (`SessionStart`/`Identity`), and a registration would
    /// hide one that doesn't.
    pub fn hooks() -> Self {
        Self {
            transport: Transport::Hook,
            decode: Decode::Hooks,
            registering: false,
        }
    }

    /// Lead each life of the transcript that `Sight::registers` admits, a life
    /// after its own end within one read included, with the start and folder the
    /// watcher's `emit_registration` would send for it, keyed by the source's
    /// registry row.
    ///
    /// Not a free choice: a transcript carrying no `SessionStart` of its own is
    /// registered in production by the watcher, so an offline driver must
    /// too; one whose head line IS a `SessionStart` gets both,
    /// as the watcher sends both.
    #[must_use]
    pub fn registering(mut self) -> Self {
        self.registering = true;
        self
    }

    /// Drive wire `lines` end to end, at one instant, as one live read.
    /// A caller that renders the scene feeds a [`Fold`] at its render's instant.
    ///
    /// # Panics
    ///
    /// As [`Fold::feed`].
    pub fn lines<I>(&self, lines: I) -> Driven
    where
        I: IntoIterator,
        I::Item: Borrow<WireLine>,
    {
        let mut fold = Fold::default();
        fold.feed(self, lines, default_now());
        fold.finish()
    }

    /// [`Self::lines`] over wire bytes ([`Fold::feed_body`]).
    pub(crate) fn body(&self, body: &WireBody) -> Driven {
        let mut fold = Fold::default();
        fold.feed_body(self, body, default_now());
        fold.finish()
    }

    /// The source and key a transcript drive's own agent keys on; `None` for
    /// hooks or records.
    fn keyed_on(&self) -> Option<(&str, &Path)> {
        let Decode::Transcript {
            source,
            logical,
            records: false,
            ..
        } = &self.decode
        else {
            return None;
        };
        // The id deriver reads the normalized key, as the watcher's does:
        // nothing heals a slot's session_id, so any other spelling keys a twin
        // of the hook-created slot forever.
        Some((source, Path::new(logical.as_str())))
    }

    /// The agent a transcript drive's lifecycle evidence is judged for, as the
    /// watcher's `own_agent`.
    fn own_agent(&self) -> Option<AgentId> {
        let (source, path) = self.keyed_on()?;
        Some(transcript_session(source, path, registry::id_deriver_for(source)).1)
    }

    /// The registration the watcher's first sight makes for this transcript:
    /// its head read off `read`, or off `head`, the transcript's start, where
    /// `read` lacks what only a head carries.
    fn first_sight(&self, read: &[u8], head: &[u8]) -> Option<Registration> {
        let (source, path) = self.keyed_on()?;
        let parent = registry::parent_extractor_for(source);
        let scan = |bytes: &[u8]| {
            // The title deriver is in the native-only `NativeTranscript` column.
            extract_head_fields(bytes, registry::cwd_extractor_for(source), None, parent)
        };
        let mut fields = scan(read);
        if fields.lack_the_head(parent) {
            fields = scan(head);
        }
        // The stand-in is no folder its head named, so it moves no desk that has
        // one.
        let stands_in = fields.cwd.is_none();
        Some(Registration {
            start: first_sight_start(
                path,
                source,
                registry::id_deriver_for(source),
                fields.cwd.unwrap_or_else(|| PathBuf::from(STAND_IN_CWD)),
                fields.parent,
            ),
            folder_unconfirmed: stands_in,
            label: None,
            meta_read: false,
        })
    }
}

/// Lines joined back into the bytes a first sight reads.
fn joined<S: AsRef<str>>(lines: impl Iterator<Item = S>) -> Vec<u8> {
    lines
        .map(|l| l.as_ref().to_owned())
        .collect::<Vec<_>>()
        .join("\n")
        .into_bytes()
}

/// Ticks `reducer` from `from` to `to`, in steps too short to read as the
/// machine's sleep, which would make no agent silent.
pub fn sweep_through(
    reducer: &mut Reducer,
    scene: &mut SceneState,
    from: SystemTime,
    to: SystemTime,
) {
    let mut at = from;
    while at < to {
        at = to.min(at + DEFAULT_POLL_INTERVAL / 2);
        reducer.tick(scene, at);
    }
}

/// The harness's one reducer fold: batches of lines from any drives of one
/// capture, each at its own instant, and ticks between them.
#[derive(Debug, Clone)]
pub struct Fold {
    reducer: Reducer,
    driven: Driven,
    /// Each registering drive's claim, through [`Sight::registers`].
    sights: HashMap<AgentId, Sighted>,
    /// The one capture every recorded read it takes comes from
    /// ([`Self::hold_read`]).
    capture: Option<Arc<Path>>,
}

/// A registering drive's claim and its transcript's head: the first read stands in for the
/// file head the watcher reads back.
#[derive(Debug, Clone, PartialEq)]
struct Sighted {
    sight: Sight,
    head: Vec<u8>,
}

/// One event a read delivers: a registration's, or the wire's own.
#[derive(Debug, Clone)]
enum Delivered {
    /// A registration's start, or the folder it sends where no line of its life
    /// decoded a `Cwd`.
    Registration(AgentEvent),
    Wire(AgentEvent),
}

impl Delivered {
    fn event(&self) -> &AgentEvent {
        match self {
            Self::Registration(event) | Self::Wire(event) => event,
        }
    }
}

impl Default for Fold {
    fn default() -> Self {
        Self {
            reducer: Reducer::new(),
            driven: Driven::empty(),
            sights: HashMap::new(),
            capture: None,
        }
    }
}

impl Fold {
    /// Decode `lines` through `drive` (blank lines skipped, every other line
    /// parsed and decoded) as one live read, and fold its lives at `at`.
    ///
    /// # Panics
    ///
    /// If the read splices two recordings: a recorded line from a capture other
    /// than the one the fold holds; a read, recorded or empty, of a registering
    /// drive's transcript keyed on no file of a capture, or on another capture's; or a
    /// meta file the fold's capture doesn't own.
    pub fn feed<I>(&mut self, drive: &Drive, lines: I, at: SystemTime)
    where
        I: IntoIterator,
        I::Item: Borrow<WireLine>,
    {
        let lines: Vec<I::Item> = lines.into_iter().collect();
        self.hold_read(drive, lines.iter().map(|l| &l.borrow().vouch));
        let text = lines.iter().map(|l| Some(l.borrow().as_str()));
        self.run(drive, text, at);
    }

    /// [`Self::feed`] over wire bytes, cut into lines as the watcher cuts them: a
    /// line that is not UTF-8 is unparseable, and costs only itself.
    ///
    /// # Panics
    ///
    /// As [`Self::feed`].
    pub fn feed_body(&mut self, drive: &Drive, body: &WireBody, at: SystemTime) {
        use crate::source::admit::{lines, whole};
        self.hold_read(drive, [&body.vouch]);
        let lines = lines(whole(body.as_bytes())).map(Result::ok);
        self.run(drive, lines, at);
    }

    /// Holds the fold to the one capture a read of `drive` comes from
    /// ([`Self::hold`]), so no read splices two recordings: the one each of its
    /// recorded lines names, and, unless the harness alone vouches for the
    /// read, the one that owns `drive`'s transcript when it registers.
    fn hold_read<'a>(&mut self, drive: &Drive, vouches: impl IntoIterator<Item = &'a Vouch>) {
        let vouches: Vec<&Vouch> = vouches.into_iter().collect();
        // An empty read names no vouch, so it holds its registering drive's
        // capture too.
        let unchecked = !vouches.is_empty() && vouches.iter().all(|v| **v == Vouch::Unchecked);
        if !unchecked && let Some((_, path)) = drive.keyed_on().filter(|_| drive.registering) {
            let (own, _) = recorded_capture(&sources_root(), path)
                .unwrap_or_else(|e| panic!("a read of a transcript no capture owns: {e}"));
            self.hold(&own.dir);
        }
        for vouch in vouches {
            if let Vouch::Capture(dir) = vouch {
                self.hold(dir);
            }
        }
    }

    /// Holds the fold to the capture at `dir`, the first it meets.
    fn hold(&mut self, dir: &Path) {
        let held = self.capture.get_or_insert_with(|| Arc::from(dir));
        assert!(
            **held == *dir,
            "{}: another capture than the fold's {}",
            dir.display(),
            held.display()
        );
    }

    /// Drops the record of steps already folded, which no later step reads.
    fn forget_steps(&mut self) {
        let Driven {
            scene,
            events,
            presence,
            registrations,
            lines,
            unparseable,
            decode_errors,
            reaches,
            waits,
            breadcrumbs,
        } = &mut self.driven;
        // Each order dates a slot's `running_ms` differently, which would keep
        // apart folds that agree on all else. Its `tool_call_count` and
        // `tokens_used` stay, since `Merges::walk`'s callers compare them.
        for slot in scene.agents.values_mut() {
            slot.running_ms = 0;
        }
        events.clear();
        presence.clear();
        registrations.clear();
        (*lines, *unparseable, *waits) = (0, 0, 0);
        decode_errors.clear();
        reaches.clear();
        breadcrumbs.clear();
    }

    /// Whether each later read, event and tick folds here as in `other`, once
    /// both [forgot their steps](Self::forget_steps).
    fn folds_alike(&self, other: &Self) -> bool {
        let Self {
            reducer,
            driven,
            sights,
            capture,
        } = self;
        reducer.folds_alike(&other.reducer)
            && *driven == other.driven
            && *sights == other.sights
            && *capture == other.capture
    }

    /// Advance to `at` with no line: past a grace window, its sweep fires.
    pub fn tick(&mut self, at: SystemTime) {
        self.reducer.tick(&mut self.driven.scene, at);
        note_reached(&self.driven.scene, &mut self.driven.reaches);
    }

    /// Everything observed so far.
    pub fn driven(&self) -> &Driven {
        &self.driven
    }

    /// Everything observed.
    pub fn finish(self) -> Driven {
        self.driven
    }

    /// Apply `delivered` at `at` as `transport` delivered it, observing the
    /// classes it reaches.
    fn apply(&mut self, transport: Transport, delivered: Delivered, at: SystemTime) {
        let event = match delivered {
            Delivered::Registration(event) => {
                self.driven.registrations.push(self.driven.events.len());
                event
            }
            Delivered::Wire(event) => event,
        };
        let waited = waiting(&self.driven.scene);
        self.reducer
            .apply(&mut self.driven.scene, event.clone(), at, transport);
        self.driven.waits += waiting(&self.driven.scene).difference(&waited).count();
        note_reached(&self.driven.scene, &mut self.driven.reaches);
        self.driven.events.push(event);
    }

    /// What `drive` leads `life` with, one life of a read of `lines`, when
    /// `drive` is registering and [`Sight::registers`] admits it, else `None`. A
    /// registering `drive`'s claim then follows `life`'s verdict.
    fn registration<S: AsRef<str>>(
        &mut self,
        drive: &Drive,
        own: Option<AgentId>,
        lines: &[Option<S>],
        life: &[AgentEvent],
    ) -> Option<Registration> {
        let id = own.filter(|_| drive.registering)?;
        let verdict = last_life(life, id);
        let read = joined(lines.iter().flatten());
        let sighted = self.sights.get(&id);
        let registers =
            Sight::registers(sighted.map(|s| &s.sight), holds_life(life), verdict, false);
        let claim = match sighted {
            Some(Sighted {
                sight: Sight::Claimed(claim),
                ..
            }) => Some(claim.clone()),
            _ if !registers => None,
            Some(Sighted { sight, head }) => {
                (drive.first_sight(&read, head)).map(|claim| match sight {
                    Sight::Ended { folder } => claim.after_an_end(folder.clone()),
                    _ => claim,
                })
            }
            None => drive.first_sight(&read, &read),
        }
        .map(|mut claim| {
            claim.take_in(life);
            claim
        });
        let sent = claim.clone().filter(|_| registers);
        let sight = match (verdict, claim.map(Sight::Claimed)) {
            (Some(Life::Ended), claim) => {
                Sight::ended(claim.as_ref().or(sighted.map(|s| &s.sight)))
            }
            (_, Some(claim)) => claim,
            (_, None) => return None,
        };
        match self.sights.entry(id) {
            Entry::Occupied(mut held) => held.get_mut().sight = sight,
            Entry::Vacant(new) => {
                let head = read.get(..HEAD_BYTES).unwrap_or(&read).to_vec();
                new.insert(Sighted { sight, head });
            }
        }
        sent
    }

    /// `None` is a line whose bytes are not UTF-8, so not JSON either.
    fn run<I, S>(&mut self, drive: &Drive, lines: I, at: SystemTime)
    where
        I: IntoIterator<Item = Option<S>>,
        S: AsRef<str>,
    {
        let own = drive.own_agent();
        let sink = BreadcrumbSink::default();
        tracing::subscriber::with_default(sink.clone(), || {
            let presence = self.driven.presence.len()..;
            let (mut read, mut decoded) = (Vec::new(), Vec::new());
            for line in lines {
                let text = line.as_ref().map(AsRef::as_ref);
                decoded.extend(
                    drive
                        .decode
                        .line(text, &mut self.driven, |_| {})
                        .unwrap_or_default(),
                );
                read.push(line);
            }
            self.send(drive, own, &read, decoded, at);
            let d = &mut self.driven;
            for msg in &d.presence[presence] {
                apply_presence(&mut d.scene, &msg.key, msg.delta.clone(), at);
            }
        });
        self.driven.breadcrumbs.extend(sink.take());
    }

    /// What one live read of `lines` delivers: each life of `decoded`
    /// ([`each_life`]) as a read of its own, led by any [`Self::registration`] it
    /// has, which also keeps the claim, and less what [`past_registration`] drops,
    /// then the meta file's events. Folds nothing: [`Self::send`] does.
    fn deliver<S: AsRef<str>>(
        &mut self,
        drive: &Drive,
        own: Option<AgentId>,
        lines: &[Option<S>],
        decoded: Vec<AgentEvent>,
    ) -> Vec<Delivered> {
        let lives = match own {
            Some(own) => each_life(decoded, own),
            None => vec![decoded],
        };
        let mut fed = Vec::new();
        for life in lives {
            let registration = self.registration(drive, own, lines, &life);
            let moved = |ev: &AgentEvent| matches!(ev, AgentEvent::Cwd { .. });
            let named = life
                .iter()
                .any(|ev| moved(ev) && Some(ev.agent_id()) == own);
            let life = match own.filter(|_| drive.registering) {
                Some(own) => {
                    let registers = registration.is_some();
                    past_registration(life, own, registers, registers)
                }
                None => life,
            };
            // The folder of a `Cwd` this life decoded is the wire's own.
            let events = registration.into_iter().flat_map(Registration::into_events);
            fed.extend(events.map(|ev| match named && moved(&ev) {
                true => Delivered::Wire(ev),
                false => Delivered::Registration(ev),
            }));
            fed.extend(life.into_iter().map(Delivered::Wire));
        }
        fed.extend(self.meta_file(drive, own).into_iter().map(Delivered::Wire));
        fed
    }

    /// What the transcript's meta file holds, read once, as the watcher's
    /// `read_meta_file`: after a read its claim stands on, the first time the
    /// file holds one whole value. Only a registering drive's key is held to a
    /// capture ([`Self::hold_read`]), so only it reads a meta file: an
    /// other drive's could be composed. Once the fold holds a capture, the
    /// meta file must be one it owns ([`recorded_meta_file`], [`Self::hold`]),
    /// since a link, in the key or in the meta file, can put it elsewhere.
    fn meta_file(&mut self, drive: &Drive, own: Option<AgentId>) -> Vec<AgentEvent> {
        let (
            Some((source, path)),
            Some(Sighted {
                sight: Sight::Claimed(claim),
                ..
            }),
        ) = (
            drive.keyed_on(),
            own.filter(|_| drive.registering)
                .and_then(|id| self.sights.get_mut(&id)),
        )
        else {
            return Vec::new();
        };
        let Some((meta_file, file)) =
            MetaFile::unread(registry::meta_file_for(source), claim, path)
        else {
            return Vec::new();
        };
        let (at, recorded) = match self.capture {
            Some(_) => match recorded_meta_file(&sources_root(), &file) {
                Ok(Some((capture, listed))) => (Some(listed), Some(capture.dir)),
                Ok(None) => (None, None),
                Err(e) => panic!("a meta file no capture owns: {e}"),
            },
            None => (Some(file), None),
        };
        let read = at
            .and_then(|at| crate::source::read_bounded_bytes(&at, MetaFile::MAX_BYTES as u64).ok());
        let events = meta_file.take(claim, read, &path.to_string_lossy(), source);
        if let Some(dir) = recorded {
            self.hold(&dir);
        }
        events
    }

    /// Fold [`Self::deliver`]'s delivery for one read.
    fn send<S: AsRef<str>>(
        &mut self,
        drive: &Drive,
        own: Option<AgentId>,
        lines: &[Option<S>],
        decoded: Vec<AgentEvent>,
        at: SystemTime,
    ) {
        for event in self.deliver(drive, own, lines, decoded) {
            self.apply(drive.transport, event, at);
            // Each event is observed BEFORE and AFTER a cascade tick, so a
            // transient class a later event resolves still counts as reached.
            self.tick(at + CASCADE_TICK);
        }
    }
}

/// Collects the events logged on [`crate::source::drift::TARGET`] while it is the
/// thread's default subscriber.
#[derive(Clone, Default)]
struct BreadcrumbSink(std::sync::Arc<std::sync::Mutex<Vec<String>>>);

impl BreadcrumbSink {
    fn take(&self) -> Vec<String> {
        let mut logged = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        std::mem::take(&mut *logged)
    }
}

impl tracing::Subscriber for BreadcrumbSink {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        metadata.target() == crate::source::drift::TARGET
    }

    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        let mut line = String::new();
        event.record(
            &mut |field: &tracing::field::Field, value: &dyn std::fmt::Debug| {
                line.push_str(&format!("{}={value:?} ", field.name()));
            },
        );
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(line.trim_end().to_owned());
    }

    fn enter(&self, _: &tracing::span::Id) {}

    fn exit(&self, _: &tracing::span::Id) {}
}

fn waiting(scene: &SceneState) -> std::collections::HashSet<AgentId> {
    (scene.agents.iter())
        .filter(|(_, slot)| matches!(slot.state, ActivityState::RequiresAction { .. }))
        .map(|(&id, _)| id)
        .collect()
}

/// Record the lifecycle class each live slot is in, once per slot and class:
/// two slots reaching one class each must not read as one slot reaching both.
fn note_reached(scene: &SceneState, reaches: &mut Vec<(AgentId, Reach)>) {
    for (&id, slot) in &scene.agents {
        let r = match &slot.state {
            ActivityState::Running {
                item:
                    Some(ToolUse {
                        kind: ToolKind::Task,
                        ..
                    }),
            } => Reach::Delegating,
            ActivityState::Running {
                item: Some(ToolUse { .. }),
            } => Reach::Running,
            ActivityState::Running { item: None } => Reach::RunningNoItem,
            ActivityState::RequiresAction { .. } => Reach::RequiresAction,
            ActivityState::Idle => continue,
        };
        if !reaches.contains(&(id, r)) {
            reaches.push((id, r));
        }
    }
}

/// A line's STRUCTURE — its top-level `type` and key names, never its values.
/// The one content-safe formatter for failure reporting.
fn shape_of(line: &str) -> String {
    const TYPE: &str = "type";
    let v = serde_json::from_str::<Value>(line).expect("drive parsed this line");
    // Key NAMES are wire-controlled too, so they route through the crate's ONE
    // terminal-egress policy; a second, laxer sanitizer here would be a
    // chokepoint bypass.
    let ty = display_safe(v.get(TYPE).and_then(Value::as_str).unwrap_or(""));
    let keys = v.as_object().map_or_else(
        || "<non-object>".to_string(),
        |o| display_safe(&o.keys().cloned().collect::<Vec<_>>().join(",")),
    );
    format!("{TYPE}={ty:?} keys=[{keys}]")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::claude_code::SOURCE_NAME as CC;

    /// `line`, composed: a rule test of the harness's own folding hands it in,
    /// as nothing past the harness can.
    fn wire(line: impl ToString) -> WireLine {
        WireLine::unchecked(line.to_string())
    }

    #[test]
    fn a_daemon_payload_reaches_the_scene_on_the_presence_channel() {
        let up = r#"{"type":"gateway_start","gatewayPort":49242,"_pixtuoid_source":"openclaw"}"#;
        let d = Drive::hooks().lines([wire(up)]);
        assert_eq!(d.scene.daemons().count(), 1, "{d:?}");
        assert!(d.events.is_empty(), "never an AgentEvent: {d:?}");
    }

    #[test]
    fn a_daemon_payload_its_decoder_refuses_is_a_decode_error() {
        let bad = r#"{"gatewayPort":49242,"_pixtuoid_source":"openclaw"}"#;
        let d = Drive::hooks().lines([wire(bad)]);
        assert_eq!(d.decode_errors.len(), 1, "{d:?}");
        assert_eq!(d.scene.daemons().count(), 0, "{d:?}");
    }

    #[test]
    fn a_breadcrumb_a_decode_logs_is_part_of_what_it_decoded() {
        let file = sources_root()
            .join("dsh/fixtures/subagent-hermetic")
            .join(HOOK_PAYLOADS);
        let lines = WireLine::read_recorded(&file).expect("the recorded delegation");
        let (line, call) = (lines.into_iter())
            .map(|l| {
                let v = serde_json::from_str::<Value>(l.as_str()).expect("json");
                (l, v)
            })
            .find(|(_, v)| v["type"] == "tool_call")
            .expect("a tool_call line");
        let crumbs = Drive::hooks().lines([line]).breadcrumbs;
        assert!(crumbs.is_empty(), "{crumbs:?}");
        let mut dropped = call;
        dropped.as_object_mut().expect("an object").remove("callId");
        let crumbs = Drive::hooks().lines([wire(&dropped)]).breadcrumbs;
        assert!(crumbs.iter().any(|c| c.contains("callId")), "{crumbs:?}");
    }

    /// An omp transcript line carrying only tool activity — nothing in it
    /// registers a session.
    fn tool_line() -> WireLine {
        wire(serde_json::json!({
            "type": "message",
            "message": {"role": "assistant", "content": [
                {"type": "toolCall", "id": "tu-1", "name": "bash", "arguments": {"command": "ls"}}
            ]}
        }))
    }

    const TRANSCRIPT: &str = "/h/.omp/agent/sessions/-h-p/2026-09-19T18-16-13-370Z_01a0bae2-133a-769f-851a-927926fbca45.jsonl";
    const SOURCE: &str = "omp";

    #[test]
    fn an_unregistering_activity_only_transcript_decodes_but_registers_nothing() {
        let d = Drive::transcript(SOURCE, TRANSCRIPT)
            .unwrap()
            .lines([tool_line()]);
        assert!(!d.events.is_empty(), "the line must decode");
        assert_eq!(
            d.registered(),
            0,
            "a JSONL event for an unknown id is a no-op"
        );
        assert!(d.reaches.is_empty());
    }

    #[test]
    fn the_first_sight_registers_and_the_wire_drives_the_slot_running() {
        let d = Drive::transcript(SOURCE, TRANSCRIPT)
            .unwrap()
            .registering()
            .lines([tool_line()]);
        assert_eq!(d.registered(), 1);
        assert_eq!(d.reached(), vec![Reach::Running]);
    }

    /// A claimed transcript re-registers on a feed showing life and on no
    /// other, and re-registering its live slot leaves one slot as it was.
    #[test]
    fn a_claimed_transcript_re_registers_only_on_a_feed_showing_life() {
        let drive = Drive::transcript(SOURCE, TRANSCRIPT).unwrap().registering();
        let at = default_now();
        let title = serde_json::json!({"type": "title_change", "id": "x", "title": "Named"});
        let no_life = serde_json::json!({"type": "thinking_level_change", "thinkingLevel": "high"});
        let slots = |fold: &Fold| {
            (fold.driven().scene.agents.values())
                .map(|slot| (slot.label.clone(), slot.parent_id))
                .collect::<Vec<_>>()
        };
        let mut fold = Fold::default();
        fold.feed(&drive, [tool_line(), wire(&title)], at);
        let first = slots(&fold);
        assert!(
            matches!(&first[..], [(label, None)] if &*label.text() == "om·Named"),
            "{first:?}"
        );
        fold.feed(&drive, [wire(&no_life)], at);
        assert_eq!(
            fold.driven().registrations.len(),
            1,
            "a feed showing no life"
        );
        fold.feed(&drive, [tool_line()], at);
        assert_eq!(fold.driven().registrations.len(), 2, "a feed showing life");
        assert_eq!(slots(&fold), first);

        let rollout = "/h/.codex/sessions/2026/10/27/rollout-2026-10-27T04-47-02-019e7762-9ded-7e33-8e5c-3b1c8f6f0a02.jsonl";
        let child = Drive::transcript("codex", rollout).unwrap().registering();
        let head = serde_json::json!({"type": "session_meta", "payload": {
            "id": "019e7762-9ded-7e33-8e5c-3b1c8f6f0a02",
            "parent_thread_id": "019e7762-9ded-7e33-8e5c-3b1c8f6f0a01",
            "cwd": "/repo",
        }});
        let call = serde_json::json!({"type": "response_item", "payload": {
            "type": "function_call", "name": "exec_command", "arguments": "{}", "call_id": "call_1",
        }});
        let mut fold = Fold::default();
        fold.feed(&child, [wire(&head), wire(&call)], at);
        let linked = slots(&fold);
        assert!(matches!(linked[..], [(_, Some(_))]), "{linked:?}");
        fold.feed(&child, [wire(&call)], at);
        // Each registration is a start and the folder its head names.
        assert_eq!(
            fold.driven().registrations.len(),
            4,
            "a child's feed showing life"
        );
        assert_eq!(slots(&fold), linked);
    }

    /// An ended session's transcript showing activity again is a new life,
    /// which the watcher first-sights again.
    #[test]
    fn an_ended_transcript_showing_activity_again_is_first_sighted_again() {
        let drive = Drive::transcript(SOURCE, TRANSCRIPT).unwrap().registering();
        let at = default_now();
        let exit = serde_json::json!({"type": "custom", "customType": "session_exit"});
        let mut fold = Fold::default();
        fold.feed(&drive, [tool_line(), wire(&exit)], at);
        let resumed = at + crate::state::reducer::EXIT_GRACE_WINDOW + CASCADE_TICK;
        fold.tick(resumed);
        assert_eq!(fold.driven().registered(), 0, "the first life walked out");
        fold.feed(&drive, [tool_line()], resumed);
        let d = fold.finish();
        assert_eq!(d.registrations.len(), 2);
        assert_eq!(d.registered(), 1, "the second life registers");
    }

    /// A trailer flushed after the end line decodes, but shows no activity: no
    /// new life.
    #[test]
    fn an_ended_transcripts_trailer_is_no_new_life() {
        let drive = Drive::transcript(SOURCE, TRANSCRIPT).unwrap().registering();
        let at = default_now();
        let exit = serde_json::json!({"type": "custom", "customType": "session_exit"});
        let mut fold = Fold::default();
        fold.feed(&drive, [tool_line(), wire(&exit)], at);
        let after = at + crate::state::reducer::EXIT_GRACE_WINDOW + CASCADE_TICK;
        fold.tick(after);
        let fed = fold.driven().events.len();
        let trailer = serde_json::json!({"type": "thinking_level_change", "thinkingLevel": "high"});
        fold.feed(&drive, [wire(&trailer)], after);
        let d = fold.finish();
        assert!(
            d.events.len() > fed,
            "the trailer must decode, or this proves nothing"
        );
        assert_eq!(d.registrations.len(), 1);
        assert_eq!(d.registered(), 0);
    }

    /// A live batch that works and ends its session walks it in and out, as a
    /// short hook session does, its header's decoded start sent too.
    #[test]
    fn a_live_batch_that_works_and_ends_walks_in_and_out() {
        let drive = Drive::transcript(SOURCE, TRANSCRIPT).unwrap().registering();
        let head = serde_json::json!({"type": "session", "cwd": "/repo/head"});
        let exit = serde_json::json!({"type": "custom", "customType": "session_exit"});
        let mut fold = Fold::default();
        let batch = [wire(&head), tool_line(), wire(&exit)];
        fold.feed(&drive, batch, default_now());
        let d = fold.finish();
        let lifecycle: Vec<&str> = (d.events.iter())
            .filter_map(|e| match e {
                AgentEvent::SessionStart { .. } => Some("start"),
                AgentEvent::SessionEnd { .. } => Some("end"),
                _ => None,
            })
            .collect();
        assert_eq!(
            (lifecycle, d.registrations.len()),
            (vec!["start", "start", "end"], 2)
        );
        let walked_out = d
            .scene
            .agents
            .values()
            .all(|slot| slot.exiting_at.is_some());
        assert!(d.registered() == 1 && walked_out, "{:?}", d.scene.agents);
    }

    /// A recording reads as the watcher reads it live: each life of it registers
    /// as a read of its own, an end stays in its life, and an end alone registers
    /// nothing.
    #[test]
    fn a_recording_is_read_live_each_life_a_read_of_its_own() {
        let drive = Drive::transcript(SOURCE, TRANSCRIPT).unwrap().registering();
        let (tool, exit, trailer) = (
            tool_line(),
            wire(serde_json::json!({"type": "custom", "customType": "session_exit"})),
            wire(serde_json::json!({"type": "thinking_level_change", "thinkingLevel": "high"})),
        );
        let lifecycle = |recording: &[&WireLine]| {
            let d = drive.lines(recording.iter().copied());
            let starts_and_ends = (d.events.iter()).filter_map(|e| match e {
                AgentEvent::SessionStart { .. } => Some("start"),
                AgentEvent::SessionEnd { .. } => Some("end"),
                _ => None,
            });
            (starts_and_ends.collect::<Vec<_>>(), d.registrations.len())
        };
        assert_eq!(lifecycle(&[&tool, &tool]), (vec!["start"], 1));
        assert_eq!(
            lifecycle(&[&tool, &exit, &trailer]),
            (vec!["start", "end"], 1)
        );
        assert_eq!(lifecycle(&[&exit, &trailer]), (vec!["end"], 0));
        let resumed = lifecycle(&[&tool, &exit, &tool]);
        assert_eq!(resumed, (vec!["start", "end", "start"], 2));
        let lives = lifecycle(&[&tool, &exit, &tool, &exit]);
        assert_eq!(lives, (vec!["start", "end", "start", "end"], 2));
    }

    /// A recording's wire is its events less every registration, those past its
    /// first life included.
    #[test]
    fn the_wire_is_every_event_but_the_registrations() {
        let exit = serde_json::json!({"type": "custom", "customType": "session_exit"});
        let recording = [tool_line(), wire(&exit), tool_line()];
        let drive = || Drive::transcript(SOURCE, TRANSCRIPT).unwrap();
        let registered = drive().registering().lines(&recording);
        assert_eq!(registered.registrations.len(), 2, "{:?}", registered.events);
        let wire: Vec<AgentEvent> = registered.into_wire().collect();
        assert_eq!(wire, drive().lines(&recording).events);
    }

    /// A new life's read that lacks the head's cwd reads the transcript's start
    /// back for it, as the watcher reads the file's head.
    #[test]
    fn a_new_lifes_registration_reads_back_the_transcripts_head() {
        let drive = Drive::transcript(SOURCE, TRANSCRIPT).unwrap().registering();
        let at = default_now();
        let head = serde_json::json!({"type": "session", "cwd": "/repo/head"});
        let exit = serde_json::json!({"type": "custom", "customType": "session_exit"});
        let mut fold = Fold::default();
        fold.feed(&drive, [wire(&head), tool_line(), wire(&exit)], at);
        let resumed = at + crate::state::reducer::EXIT_GRACE_WINDOW + CASCADE_TICK;
        fold.tick(resumed);
        let fed = fold.driven().events.len();
        fold.feed(&drive, [tool_line()], resumed);
        let d = fold.finish();
        assert!(
            matches!(&d.events[fed], AgentEvent::SessionStart { cwd, .. } if cwd == Path::new("/repo/head")),
            "the second life's registration: {:?}",
            d.events[fed]
        );
    }

    /// A session that moved within one read registers in the folder it moved
    /// to, as the watcher's does.
    #[test]
    fn a_registration_names_the_folder_its_read_moved_to() {
        let session = "/h/session-state/0b1e/events.jsonl";
        let drive = Drive::transcript("copilot", session).unwrap().registering();
        let line = |kind: &str, data: Value| wire(serde_json::json!({"type": kind, "data": data}));
        let mut fold = Fold::default();
        let read = [
            line(
                "session.start",
                serde_json::json!({"sessionId": "0b1e", "context": {"cwd": "/work/old"}}),
            ),
            line(
                "session.context_changed",
                serde_json::json!({"cwd": "/work/new"}),
            ),
        ];
        fold.feed(&drive, read, default_now());
        let d = fold.finish();
        let start = &d.events[d.registrations[0]];
        assert!(
            matches!(start, AgentEvent::SessionStart { cwd, .. } if cwd == Path::new("/work/new")),
            "{start:?}"
        );
    }

    /// A read that registers sends the folder it ends in alone, as the watcher's
    /// does (`a_read_that_registers_sends_no_folder_it_left`).
    #[test]
    fn a_registering_read_sends_no_folder_it_left() {
        let session = "/h/session-state/0b1e/events.jsonl";
        let drive = Drive::transcript("copilot", session).unwrap().registering();
        let line = |kind: &str, data: Value| wire(serde_json::json!({"type": kind, "data": data}));
        let changed = |to: &str| line("session.context_changed", serde_json::json!({"cwd": to}));
        let start = serde_json::json!({"sessionId": "0b1e", "context": {"cwd": "/work/old"}});
        let mut fold = Fold::default();
        let read = [
            line("session.start", start),
            changed("/work/mid"),
            changed("/"),
        ];
        fold.feed(&drive, read, default_now());
        let d = fold.finish();
        let moves: Vec<_> = (d.events.iter())
            .filter_map(|e| match e {
                AgentEvent::Cwd { cwd, .. } => Some(&**cwd),
                _ => None,
            })
            .collect();
        assert_eq!(moves, [Path::new("/")], "{:?}", d.events);
        let labels: Vec<_> = d.scene.agents.values().map(|s| &*s.label).collect();
        assert_eq!(labels, ["cp"]);
    }

    /// A move the wire made counts as the wire's, though the registration sends
    /// it.
    #[test]
    fn a_registrations_folder_is_the_wires_only_where_its_read_moved() {
        let session = "/h/session-state/0b1e/events.jsonl";
        let line = |kind: &str, data: Value| wire(serde_json::json!({"type": kind, "data": data}));
        let start = serde_json::json!({"sessionId": "0b1e", "context": {"cwd": STAND_IN_CWD}});
        let start = line("session.start", start);
        let moved = line(
            "session.context_changed",
            serde_json::json!({"cwd": "/work"}),
        );
        for (read, sent, wired) in [(vec![start.clone()], 1, 0), (vec![start, moved], 1, 1)] {
            let drive = Drive::transcript("copilot", session).unwrap().registering();
            let mut fold = Fold::default();
            fold.feed(&drive, read, default_now());
            let d = fold.finish();
            let moves = |events: &[AgentEvent]| {
                let is = |e: &&AgentEvent| matches!(e, AgentEvent::Cwd { .. });
                events.iter().filter(is).count()
            };
            assert_eq!(moves(&d.events), sent, "{:?}", d.events);
            let wire: Vec<AgentEvent> = d.into_wire().collect();
            assert_eq!(moves(&wire), wired, "{wire:?}");
        }
    }

    /// The head an ended session's file still opens with moves no desk in its
    /// next life, as the watcher takes it.
    #[test]
    fn a_new_lifes_registration_moves_no_desk_to_the_heads_folder() {
        let session = "/h/session-state/0b1e/events.jsonl";
        let line = |kind: &str, data: Value| wire(serde_json::json!({"type": kind, "data": data}));
        let start = serde_json::json!({"sessionId": "0b1e", "context": {"cwd": "/work/a"}});
        let call = serde_json::json!({"toolCallId": "t", "toolName": "view"});
        let drive = Drive::transcript("copilot", session).unwrap().registering();
        let mut fold = Fold::default();
        let first = [
            line("session.start", start),
            line("session.shutdown", serde_json::json!({})),
        ];
        fold.feed(&drive, first, default_now());
        let before = fold.driven().events.len();
        fold.feed(&drive, [line("tool.execution_start", call)], default_now());
        let next = &fold.driven().events[before..];
        assert!(
            matches!(
                next,
                [
                    AgentEvent::SessionStart { .. },
                    AgentEvent::ToolUseStart { .. }
                ]
            ),
            "{next:?}"
        );
    }

    /// As the watcher's registration does
    /// (`a_new_life_starts_in_the_folder_the_last_one_ended_in`).
    #[test]
    fn a_new_lifes_registration_names_the_folder_the_last_one_ended_in() {
        let session = "/h/session-state/0b1e/events.jsonl";
        let line = |kind: &str, data: Value| wire(serde_json::json!({"type": kind, "data": data}));
        let start = serde_json::json!({"sessionId": "0b1e", "context": {"cwd": "/work/a"}});
        let moved = serde_json::json!({"cwd": "/work/b"});
        let call = serde_json::json!({"toolCallId": "t", "toolName": "view"});
        let drive = Drive::transcript("copilot", session).unwrap().registering();
        let mut fold = Fold::default();
        let first = [
            line("session.start", start),
            line("session.context_changed", moved),
            line("session.shutdown", serde_json::json!({})),
        ];
        fold.feed(&drive, first, default_now());
        let before = fold.driven().events.len();
        fold.feed(&drive, [line("tool.execution_start", call)], default_now());
        let next = &fold.driven().events[before];
        assert!(
            matches!(next, AgentEvent::SessionStart { cwd, .. } if cwd == Path::new("/work/b")),
            "{next:?}"
        );
    }

    /// As the watcher's registration does.
    #[test]
    fn a_registrations_folder_replaces_the_one_a_hook_named() {
        let path = "/h/.claude/projects/-repo/0b1e.jsonl";
        let hook = serde_json::json!({
            "hook_event_name": "SessionStart",
            "session_id": "0b1e",
            "transcript_path": path,
            "cwd": "/repo/sub",
            "_pixtuoid_source": "claude-code",
        });
        let line = serde_json::json!({
            "type": "user",
            "cwd": "/repo",
            "message": {"role": "user", "content": "hi"},
        });
        let mut fold = Fold::default();
        fold.feed(&Drive::hooks(), [wire(&hook)], default_now());
        let transcript = Drive::transcript("claude-code", path)
            .unwrap()
            .registering();
        fold.feed(&transcript, [wire(&line)], default_now());
        let slots = fold.finish().scene.agents;
        let desks: Vec<_> = (slots.values()).map(|s| (&*s.cwd, &*s.label)).collect();
        assert_eq!(desks, [(Path::new("/repo"), "cc·repo")]);
    }

    /// One feed holding a life, its own end and a life after it registers the
    /// second life again before its events, as the watcher's read does.
    #[test]
    fn a_life_after_its_own_end_registers_again_within_one_feed() {
        let drive = Drive::transcript(SOURCE, TRANSCRIPT).unwrap().registering();
        let exit = serde_json::json!({"type": "custom", "customType": "session_exit"});
        let mut fold = Fold::default();
        let feed = [tool_line(), wire(&exit), tool_line()];
        fold.feed(&drive, feed, default_now());
        let d = fold.finish();
        let lifecycle: Vec<&str> = (d.events.iter())
            .filter_map(|e| match e {
                AgentEvent::SessionStart { .. } => Some("start"),
                AgentEvent::SessionEnd { .. } => Some("end"),
                AgentEvent::ToolUseStart { .. } => Some("tool"),
                _ => None,
            })
            .collect();
        let want = vec!["start", "tool", "end", "start", "tool"];
        assert_eq!((lifecycle, d.registrations.len()), (want, 2));
    }

    /// Under Windows' path-key normalization, which rewrites `TRANSCRIPT`'s
    /// case, the first sight still registers the slot the tool line drives: both key
    /// on ONE normalized string.
    #[test]
    fn the_first_sight_and_the_decoder_share_the_normalized_key() {
        let key = crate::id::normalize_key_inner(true, TRANSCRIPT);
        assert_ne!(
            key, TRANSCRIPT,
            "a key normalization leaves alone proves nothing"
        );
        let d = Drive::keyed(SOURCE, &key)
            .unwrap()
            .registering()
            .lines([tool_line()]);
        assert_eq!(d.registered(), 1);
        assert_eq!(d.reached(), vec![Reach::Running]);
    }

    #[test]
    fn blank_lines_are_skipped_and_non_json_counts_as_unparseable() {
        let lines = ["", "   ", "not json at all", "{}"];
        let d = (Drive::transcript(SOURCE, TRANSCRIPT).unwrap()).lines(lines.map(wire));
        assert_eq!(d.lines, 2, "only the non-blank lines are driven");
        assert_eq!(d.unparseable, 1);
        assert!(d.decode_errors.is_empty());
    }

    /// A body is cut as the watcher cuts a read (`source::admit`), so a census
    /// counts what the watcher reads: a line that is not UTF-8 costs only
    /// itself, and an unterminated last one waits for its end.
    #[test]
    fn a_body_is_cut_as_the_watcher_cuts_a_read() {
        let line = tool_line();
        let line = line.as_str().as_bytes();
        let body = [line, b"\n{\"x\":\"\xff\"}\n", line].concat();
        let d = (Drive::transcript(SOURCE, TRANSCRIPT).unwrap()).body(&WireBody::unchecked(body));
        assert_eq!((d.lines, d.unparseable), (2, 1));
        assert!(!d.events.is_empty(), "the whole UTF-8 line decodes");
    }

    /// A recorded file is one a capture owns (`Capture::files`), in a capture
    /// the layout's own enumeration lists (`captures`) whose provenance
    /// parses: none beside a hand-built decoder input under `decode/`, no
    /// stray file, and none in a capture with no provenance.
    #[test]
    fn a_recorded_file_is_one_a_listed_capture_owns() {
        let root = tempfile::tempdir().expect("tempdir");
        let provenance = sources_root().join("dsh/fixtures/subagent-hermetic/provenance.json");
        let written = |module: &str, scenario: &str, recorded: bool, name: &str| {
            let dir = fixtures_dir(root.path(), module).join(scenario);
            std::fs::create_dir_all(&dir).expect("mkdir");
            if recorded {
                std::fs::copy(&provenance, dir.join(PROVENANCE)).expect("copy");
            }
            let file = dir.join(name);
            std::fs::write(&file, "{}\n").expect("write");
            file
        };
        let owned = written("dsh", "scenario", true, HOOK_PAYLOADS);
        assert!(recorded_bytes(root.path(), &owned).is_ok());
        let refused = [
            written("decode", "scenario", true, HOOK_PAYLOADS),
            written("dsh", "scenario", true, "extra.txt"),
            written("dsh", "unrecorded", false, HOOK_PAYLOADS),
        ];
        for file in &refused {
            assert!(recorded_bytes(root.path(), file).is_err(), "{file:?}");
        }
    }

    /// A recorded file is framed as its pipeline frames it (`wire_units`): a
    /// meta file is one value, whatever its line breaks or the name a link
    /// reaches it by.
    #[test]
    fn a_recorded_meta_file_is_one_unit() {
        let root = tempfile::tempdir().expect("tempdir");
        let capture = fixtures_dir(root.path(), CC).join("scenario");
        let subagents = capture.join("s1/subagents");
        std::fs::create_dir_all(&subagents).expect("mkdir");
        let provenance = sources_root().join("dsh/fixtures/subagent-hermetic/provenance.json");
        std::fs::copy(&provenance, capture.join(PROVENANCE)).expect("copy");
        std::fs::write(subagents.join("agent-a1.jsonl"), "{}\n").expect("write");
        let meta = subagents.join("agent-a1.meta.json");
        std::fs::write(&meta, "{\n  \"agentType\": \"general-purpose\"\n}").expect("write");
        let lines = |file: &Path| -> Vec<String> {
            (recorded_lines(root.path(), file)
                .expect("recorded")
                .into_iter())
            .map(|unit| unit.line)
            .collect()
        };
        let units = lines(&meta);
        assert_eq!(units.len(), 1, "{units:?}");
        #[cfg(unix)]
        {
            // Listed too, and sorted before the meta file it links to.
            let hooks = capture.join(HOOK_PAYLOADS);
            std::os::unix::fs::symlink(&meta, &hooks).expect("link");
            assert_eq!(lines(&meta), units);
            assert_eq!(lines(&hooks), units);
        }
    }

    /// A held fold takes a meta file for absent only where no file is there:
    /// one in a capture with no provenance is refused.
    #[test]
    fn a_meta_file_is_absent_only_where_no_file_is() {
        let root = tempfile::tempdir().expect("tempdir");
        let unrecorded = fixtures_dir(root.path(), "dsh").join("unrecorded");
        std::fs::create_dir_all(&unrecorded).expect("mkdir");
        let meta = unrecorded.join("agent-a1.meta.json");
        let absent = recorded_meta_file(root.path(), &meta).expect("absent");
        assert!(absent.is_none(), "{absent:?}");
        std::fs::write(&meta, "{}").expect("write");
        assert!(recorded_meta_file(root.path(), &meta).is_err());
    }

    /// `scenario`'s claude-code capture.
    fn capture(scenario: &str) -> PathBuf {
        fixtures_dir(&sources_root(), CC).join(scenario)
    }

    /// `scenario`'s claude-code transcript of its child, which keeps a meta file
    /// beside it, or of its root.
    fn recorded_transcript(scenario: &str, child: bool) -> PathBuf {
        (transcripts_in(CC, &capture(scenario)).into_iter())
            .find(|t| detect_parent_id(t, CC).is_some() == child)
            .expect("its transcript")
    }

    /// `scenario`'s claude-code hook payloads.
    fn recorded_hooks(scenario: &str) -> Vec<WireLine> {
        WireLine::read_recorded(&capture(scenario).join(HOOK_PAYLOADS)).expect("recorded")
    }

    /// A subagent's transcript of no capture's.
    const COMPOSED_CHILD: &str =
        "/x/projects/-r/6179491d-0d5e-4aa2-b662-c8a783e79e48/subagents/agent-zz.jsonl";

    /// A recorded line keyed on a transcript no capture owns fails: it would
    /// pin what the recording never showed on a key no one recorded.
    #[test]
    #[should_panic(expected = "a read of a transcript no capture owns")]
    fn a_recorded_line_fed_to_a_transcript_outside_every_capture_fails() {
        let child = recorded_transcript("subagent-stop-hook-fg-hermetic", true);
        let lines = WireLine::read_recorded(&child).expect("recorded");
        let drive = Drive::transcript(CC, COMPOSED_CHILD).expect("a transcript");
        drive.registering().lines(&lines);
    }

    /// An empty read registers its drive's transcript, so one no capture owns
    /// fails too, as a recorded line keyed there does.
    #[test]
    #[should_panic(expected = "a read of a transcript no capture owns")]
    fn an_empty_read_of_a_transcript_outside_every_capture_fails() {
        let drive = Drive::transcript(CC, COMPOSED_CHILD).expect("a transcript");
        drive.registering().lines(std::iter::empty::<WireLine>());
    }

    /// One recording's lines keyed on another's transcript would read that
    /// other's meta file as theirs: the drive fails instead.
    #[test]
    #[should_panic(expected = "another capture")]
    fn lines_keyed_on_another_recordings_transcript_fail() {
        let child = recorded_transcript("subagent-hermetic", true);
        let lines = WireLine::read_recorded(&child).expect("recorded");
        let other = recorded_transcript("subagent-stop-hook-fg-hermetic", true);
        let drive = Drive::transcript_at(CC, &other).expect("a transcript");
        drive.registering().lines(&lines);
    }

    /// An empty read folded after another recording's hooks holds its own
    /// capture, though no meta file sits beside a root's transcript.
    #[test]
    #[should_panic(expected = "another capture")]
    fn an_empty_read_after_another_recordings_hooks_fails() {
        let mut fold = Fold::default();
        fold.feed(
            &Drive::hooks(),
            recorded_hooks("subagent-hermetic"),
            default_now(),
        );
        let root = recorded_transcript("subagent-stop-hook-fg-hermetic", false);
        let drive = Drive::transcript_at(CC, &root).expect("a transcript");
        fold.feed(
            &drive.registering(),
            std::iter::empty::<WireLine>(),
            default_now(),
        );
    }

    /// A fold holds one capture across its calls: a second recording's hooks
    /// fail.
    #[test]
    #[should_panic(expected = "another capture")]
    fn a_fold_of_two_recordings_fails_across_calls() {
        let mut fold = Fold::default();
        let hooks = Drive::hooks();
        fold.feed(&hooks, recorded_hooks("subagent-hermetic"), default_now());
        let other = recorded_hooks("subagent-stop-hook-fg-hermetic");
        fold.feed(&hooks, other, default_now());
    }

    /// An empty first feed holds its transcript's capture too.
    #[test]
    #[should_panic(expected = "another capture")]
    fn an_empty_first_feed_holds_its_transcripts_capture() {
        let child = recorded_transcript("subagent-stop-hook-fg-hermetic", true);
        let drive = Drive::transcript_at(CC, &child).expect("a transcript");
        let mut fold = Fold::default();
        fold.feed(
            &drive.registering(),
            std::iter::empty::<WireLine>(),
            default_now(),
        );
        let other = recorded_hooks("subagent-hermetic");
        fold.feed(&Drive::hooks(), other, default_now());
    }

    /// One recording's hooks merged with another's transcript fail.
    #[test]
    #[should_panic(expected = "another capture")]
    fn merging_two_recordings_fails() {
        let child = recorded_transcript("subagent-stop-hook-fg-hermetic", true);
        let lines = WireLine::read_recorded(&child).expect("recorded");
        let drive = Drive::transcript_at(CC, &child).expect("a transcript");
        let hooks = recorded_hooks("subagent-hermetic");
        let _ = drive.registering().merges(&hooks, &lines);
    }

    /// A registering drive keyed on `dir`'s `p/subagents/agent-a1.jsonl`, a link to
    /// a recorded child's transcript, fed that child's lines, with its meta file
    /// a link to `meta`.
    #[cfg(unix)]
    fn feed_linked_child(dir: &Path, meta: &Path) {
        let child = recorded_transcript("subagent-stop-hook-fg-hermetic", true);
        let lines = WireLine::read_recorded(&child).expect("recorded");
        let key = dir.join("p/subagents/agent-a1.jsonl");
        std::fs::create_dir_all(key.parent().expect("a parent")).expect("mkdir");
        std::os::unix::fs::symlink(&child, &key).expect("link the key");
        let linked = meta_file_of(CC, &key).expect("a subagent's");
        std::os::unix::fs::symlink(meta, &linked).expect("link the meta file");
        let drive = Drive::transcript_at(CC, &key).expect("a transcript");
        drive.registering().lines(&lines);
    }

    /// A meta file is read as any recorded file is: one linked to a file
    /// outside its transcript's capture fails, as a linked transcript does.
    #[cfg(unix)]
    #[test]
    #[should_panic(expected = "a meta file no capture owns")]
    fn a_meta_file_linked_out_of_its_capture_fails() {
        let d = tempfile::tempdir().expect("tempdir");
        let outside = d.path().join("outside.json");
        let dispatch = r#"{"requestShape":"foreground","toolUseId":"toolu_outside"}"#;
        std::fs::write(&outside, dispatch).expect("write");
        feed_linked_child(d.path(), &outside);
    }

    /// A meta file linked into another recording fails: the fold holds its
    /// transcript's capture.
    #[cfg(unix)]
    #[test]
    #[should_panic(expected = "another capture")]
    fn a_meta_file_linked_into_another_capture_fails() {
        let d = tempfile::tempdir().expect("tempdir");
        let other = recorded_transcript("subagent-hermetic", true);
        feed_linked_child(d.path(), &meta_file_of(CC, &other).expect("its meta file"));
    }

    /// A drive that isn't registering reads no meta file, though another's claim
    /// shares its id: its key is held to no capture, so its meta file may be
    /// composed.
    #[test]
    fn an_unregistering_drive_reads_no_meta_file() {
        let child = recorded_transcript("subagent-hermetic", true);
        let meta = meta_file_of(CC, &child).expect("its meta file");
        // Keyed on a recorded file whose own meta file is absent, so its claim
        // stays unread.
        let registering = Drive::transcript_at(CC, &meta)
            .expect("a key")
            .registering();
        let mut fold = Fold::default();
        fold.feed(&registering, std::iter::empty::<WireLine>(), default_now());
        let d = tempfile::tempdir().expect("tempdir");
        let stem = meta.file_stem().expect("a stem").to_string_lossy();
        let key = d.path().join("p/subagents").join(format!("{stem}.jsonl"));
        let composed = meta_file_of(CC, &key).expect("a subagent's");
        std::fs::create_dir_all(composed.parent().expect("a parent")).expect("mkdir");
        let dispatch = r#"{"requestShape":"foreground","toolUseId":"toolu_composed"}"#;
        std::fs::write(&composed, dispatch).expect("write");
        let fed = fold.driven().events.len();
        let bare = Drive::transcript_at(CC, &key).expect("a key");
        fold.feed(&bare, std::iter::empty::<WireLine>(), default_now());
        assert_eq!(
            fold.driven().events[fed..],
            [],
            "{:?}",
            fold.driven().events
        );
    }

    /// A local corpus is what its source's watcher reads under the root the
    /// host resolves for it, each transcript with its bytes.
    #[cfg(feature = "native")]
    #[test]
    fn a_local_corpus_is_the_transcripts_under_its_sources_resolved_root() {
        let var = (registry::descriptor_for(CC).and_then(|d| d.home_env)).expect("an override");
        let home = tempfile::tempdir().expect("tempdir");
        let resolved = || temp_env::with_var(var, Some(home.path()), || LocalCorpus::of(CC));
        let root = resolved().expect("a root").root;
        assert!(root.starts_with(home.path()), "{root:?}");
        let transcript = root.join("-repo/0b9f3c1e-1111-4222-8333-944455556666.jsonl");
        std::fs::create_dir_all(transcript.parent().expect("a parent")).expect("mkdir");
        std::fs::write(&transcript, "{}\n").expect("write");
        let corpus = resolved().expect("a root");
        let read: Vec<_> = (corpus.read())
            .map(|(f, body)| (f.to_path_buf(), body.expect("read").as_bytes().to_vec()))
            .collect();
        assert_eq!(read, [(transcript, b"{}\n".to_vec())]);
    }

    /// A committed capture's file reads as recorded, and a file written
    /// anywhere else does not: a test's own, a hand-built decoder input, or one
    /// a `..` reaches from a capture.
    #[test]
    fn only_a_committed_captures_file_reads_as_recorded() {
        let capture = sources_root().join("dsh/fixtures/subagent-hermetic");
        let recorded = capture.join(HOOK_PAYLOADS);
        let lines = WireLine::read_recorded(&recorded).expect("recorded");
        assert!(!lines.is_empty());
        assert!(WireBody::read_recorded(&recorded).is_ok());
        let d = tempfile::tempdir().expect("tempdir");
        let composed = d.path().join(HOOK_PAYLOADS);
        std::fs::write(&composed, "{}\n").expect("write");
        let decoder_input = Path::new("decode/fixtures/hooks/pre_tool_use_write.json");
        let unrecorded = [
            composed,
            sources_root().join(decoder_input),
            capture.join("../../..").join(decoder_input),
        ];
        for file in &unrecorded {
            assert!(WireLine::read_recorded(file).is_err(), "{file:?}");
            assert!(WireBody::read_recorded(file).is_err(), "{file:?}");
        }
    }

    /// A recorded dsh capture `scenario` under `root`, holding `bytes` as its
    /// hook payloads, and that file.
    fn hooks_in(root: &Path, scenario: &str, bytes: &[u8]) -> PathBuf {
        let dir = fixtures_dir(root, "dsh").join(scenario);
        std::fs::create_dir_all(&dir).expect("mkdir");
        let provenance = sources_root().join("dsh/fixtures/subagent-hermetic/provenance.json");
        std::fs::copy(provenance, dir.join(PROVENANCE)).expect("copy");
        let hooks = dir.join(HOOK_PAYLOADS);
        std::fs::write(&hooks, bytes).expect("write");
        hooks
    }

    /// Whether `file`'s refusal under `root` names it.
    fn names_it(root: &Path, file: &Path) -> bool {
        let refused = recorded_lines(root, file).expect_err("refused").to_string();
        refused.contains(&*file.to_string_lossy())
    }

    /// A recorded read that fails names its file, wherever it fails: missing,
    /// in no capture, in one with no provenance, none of its capture's files,
    /// or not UTF-8.
    #[test]
    fn a_failed_recorded_read_names_its_file() {
        let root = tempfile::tempdir().expect("tempdir");
        let written = |file: PathBuf| {
            std::fs::create_dir_all(file.parent().expect("a parent")).expect("mkdir");
            std::fs::write(&file, "{}\n").expect("write");
            file
        };
        let stray = hooks_in(root.path(), "stray", b"{}\n").with_file_name("extra.txt");
        let unrecorded = fixtures_dir(root.path(), "dsh").join("unrecorded");
        let reads = [
            root.path().join("missing.jsonl"),
            written(root.path().join("loose.jsonl")),
            written(unrecorded.join(HOOK_PAYLOADS)),
            written(stray),
            hooks_in(root.path(), "not-utf8", b"\xff\n"),
        ];
        for file in reads {
            assert!(names_it(root.path(), &file), "{file:?}");
        }
    }

    /// An unreadable recorded file's refusal names it too, from its read.
    #[cfg(unix)]
    #[test]
    fn an_unreadable_recorded_file_is_named() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().expect("tempdir");
        let unreadable = hooks_in(root.path(), "unreadable", b"{}\n");
        let none = std::fs::Permissions::from_mode(0o000);
        std::fs::set_permissions(&unreadable, none).expect("chmod");
        // A root reads it anyway, and then this proves nothing.
        if std::fs::read(&unreadable).is_err() {
            assert!(names_it(root.path(), &unreadable), "{unreadable:?}");
        }
    }

    #[test]
    fn a_hook_payload_registers_itself_with_no_registration() {
        let payload = serde_json::json!({
            "_pixtuoid_source": "claude-code",
            "hook_event_name": "SessionStart",
            "session_id": "ses-h",
            "cwd": "/repo"
        })
        .to_string();
        let d = Drive::hooks().lines([wire(payload)]);
        assert_eq!(d.registered(), 1);
    }

    #[test]
    fn transcript_is_none_for_hook_only_daemon_and_unknown_sources() {
        assert!(Drive::transcript("kimi", "/x.jsonl").is_none());
        assert!(Drive::transcript("openclaw", "/x.jsonl").is_none());
        assert!(Drive::transcript("not-a-source", "/x.jsonl").is_none());
    }

    /// A hook payload the dispatcher rejects (no `hook_event_name`), carrying
    /// prose under a key — what the failure report must NOT echo back to a terminal.
    const PROSE_LINE: &str =
        r#"{"_pixtuoid_source":"claude-code","type":"assistant","secret":"do not print me"}"#;

    #[test]
    fn a_decoder_error_is_recorded_with_the_lines_shape_not_its_content() {
        let d = Drive::hooks().lines([wire(PROSE_LINE)]);

        assert_eq!(d.decode_errors.len(), 1);
        assert_eq!(d.decode_errors[0].line, 1);
        assert_eq!(
            d.decode_errors[0].message,
            "claude-code payload has no hook_event_name"
        );
        let shape = &d.decode_errors[0].shape;
        assert!(
            !shape.contains("do not print me"),
            "the shape must carry key NAMES only, got {shape}"
        );
        assert!(shape.contains("type=\"assistant\""), "got {shape}");
        assert!(shape.contains("secret"), "got {shape}");
    }

    #[test]
    fn wire_events_excludes_the_registration_so_garbage_scores_zero() {
        let garbage = ["not json at all", r#"{"totally":"unrelated"}"#];
        let d = Drive::transcript(SOURCE, TRANSCRIPT)
            .unwrap()
            .registering()
            .lines(garbage.map(wire));
        assert_eq!(
            d.registered(),
            1,
            "the registration makes a slot even for garbage — that is WHY the census \
             cannot count it"
        );
        assert_eq!(d.wire_events(), 0, "no wire event came out of garbage");
        assert_eq!(
            d.events.len(),
            1,
            "the one event is the registration itself"
        );

        let d = Drive::transcript(SOURCE, TRANSCRIPT)
            .unwrap()
            .registering()
            .lines([tool_line()]);
        assert_eq!(d.registrations.len(), 1);
        assert_eq!(d.wire_events(), d.events.len() - 1);

        let d = Drive::transcript(SOURCE, TRANSCRIPT)
            .unwrap()
            .lines([tool_line()]);
        assert_eq!(d.registrations.len(), 0);
        assert_eq!(d.wire_events(), d.events.len());
    }

    #[test]
    fn line_failure_display_carries_position_and_shape_not_content() {
        let d = Drive::hooks().lines([wire(PROSE_LINE)]);
        let rendered = d.decode_errors[0].to_string();
        assert!(rendered.starts_with("line 1: "), "got {rendered}");
        assert!(rendered.contains("type=\"assistant\""), "got {rendered}");
        assert!(
            rendered.ends_with(": claude-code payload has no hook_event_name"),
            "got {rendered}"
        );
        assert!(
            !rendered.contains("do not print me"),
            "Display must not echo the line's values, got {rendered}"
        );
    }

    #[test]
    fn a_transient_class_resolved_by_a_later_line_still_counts_as_reached() {
        let start = tool_line();
        let end = wire(serde_json::json!({
            "type": "message",
            "message": {"role": "toolResult", "toolCallId": "tu-1"}
        }));
        let d = Drive::transcript(SOURCE, TRANSCRIPT)
            .unwrap()
            .registering()
            .lines([start, end]);
        assert!(
            d.reached().contains(&Reach::Running),
            "the resolved tool call must still count as reached, got {:?}",
            d.reaches
        );
    }

    /// The fold's own fields, as `reducers_that_differ_in_one_field_do_not_fold_alike`
    /// holds the reducer's.
    #[test]
    fn folds_that_differ_in_one_field_do_not_fold_alike() {
        let id = AgentId::from_parts("claude-code", "s");
        let (mut reduced, mut drove, mut sighted, mut held) = (
            Fold::default(),
            Fold::default(),
            Fold::default(),
            Fold::default(),
        );
        let mut scene = SceneState::uniform(DRIVEN_DESKS);
        reduced.reducer.apply(
            &mut scene,
            AgentEvent::turn_end(id),
            SystemTime::UNIX_EPOCH,
            Transport::Hook,
        );
        drove.driven.lines += 1;
        let head = Vec::new();
        let sight = Sight::ended(None);
        sighted.sights.insert(id, Sighted { sight, head });
        held.capture = Some(Arc::from(Path::new("capture")));
        assert!(Fold::default().folds_alike(&Fold::default()));
        for (field, other) in [
            ("reducer", reduced),
            ("driven", drove),
            ("sights", sighted),
            ("capture", held),
        ] {
            assert!(!Fold::default().folds_alike(&other), "{field}");
        }
    }
}
