//! Shared decoder utilities used by per-source decoders. Hook payload decoding
//! lives here because the hook socket is shared: where each payload names its event and session
//! is read here, then it is dispatched to its source's own arms or the shared CC-shaped ones.

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::AgentId;
use crate::id::normalize_path_key;
use crate::source::registry::{Envelope, HookDecoding, SessionField};
use crate::source::{AgentEvent, RequestKeys, Resolution, ToolDetail};
use crate::state::ToolKind;

/// The JSONL line-decoder fn pointer: `(transcript_path, source, raw_line) ->
/// events`. Defined HERE, NOT in the `native`-gated `jsonl` module, so the
/// registry's `SourceDescriptor` can name it in a `--no-default-features` (wasm)
/// build.
pub(crate) type LineDecoder = fn(&str, &str, Value) -> Vec<AgentEvent>;

/// A decoder's answer: its events, or why it refused the input.
pub type DecodeResult<T> = std::result::Result<T, DecodeError>;

/// Why a decoder refused a hook payload. The caller logs it and drops the input;
/// every wire-borne string in it is `display_safe`d.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum DecodeError {
    /// The payload isn't a JSON object.
    #[non_exhaustive]
    #[error("{cli} payload must be an object")]
    NotAnObject {
        /// The wire's source name.
        cli: String,
    },
    /// A field the input needs is absent or empty.
    #[non_exhaustive]
    #[error("{cli} {} has no {field}", .context.as_deref().unwrap_or(PAYLOAD))]
    Missing {
        /// The wire's source name.
        cli: String,
        /// The event or part of the payload the field belongs to, when it
        /// isn't the payload itself.
        context: Option<String>,
        /// The field.
        field: &'static str,
    },
    /// An event name the decoder has no arm for.
    #[non_exhaustive]
    #[error("unsupported {cli} event: {event}")]
    Unsupported {
        /// The wire's source name.
        cli: String,
        /// The event name.
        event: String,
    },
    /// A field present but outside what the wire allows.
    #[non_exhaustive]
    #[error("{cli} {field}: {reason}")]
    Invalid {
        /// The wire's source name.
        cli: String,
        /// The field.
        field: &'static str,
        /// What was wrong with it.
        reason: String,
    },
}

impl DecodeError {
    pub(crate) fn not_an_object(cli: &str) -> Self {
        Self::NotAnObject {
            cli: display_safe(cli),
        }
    }

    fn missing(cli: &str, context: Option<&str>, field: &'static str) -> Self {
        Self::Missing {
            cli: display_safe(cli),
            context: context.map(display_safe),
            field,
        }
    }

    fn unsupported(cli: &str, event: &str) -> Self {
        Self::Unsupported {
            cli: display_safe(cli),
            event: display_safe(event),
        }
    }

    pub(crate) fn invalid(cli: &str, field: &'static str, reason: impl std::fmt::Display) -> Self {
        Self::Invalid {
            cli: display_safe(cli),
            field,
            reason: display_safe(&reason.to_string()),
        }
    }
}

/// The first-sight cwd-extractor fn pointer: ONE parsed transcript line → the
/// working dir it carries, if any. Each transcript-bearing source's registry row
/// names its own extractor and the JSONL walker's head scan dispatches by the
/// source being scanned, so one source's shape is never tried against another
/// source's transcript (a foreign-shaped line — e.g. a codex-style
/// `payload.cwd` inside a CC transcript — must not label the session with a
/// foreign, identity-bearing cwd).
pub(crate) type CwdExtractor = fn(&Value) -> Option<PathBuf>;

/// The first-sight parent-extractor fn pointer: ONE parsed transcript line → the
/// parent's session key it names, for a transcript whose flat path names none
/// (`detect_parent_id` reads a nested one), on or before its cwd's line.
pub(crate) type ParentExtractor = fn(&Value) -> Option<String>;

/// A file a CLI writes beside a transcript about that transcript's session,
/// one JSON value it rewrites whole rather than appends to: read once its
/// session registers, by the watcher and `harness::Drive` alike, the first
/// time it holds a whole value, since the CLI may write it after the
/// transcript's first lines.
#[derive(Debug, Clone, Copy)]
#[cfg_attr(
    not(any(feature = "native", feature = "harness")),
    expect(dead_code, reason = "only a tree walk reads it")
)]
pub(crate) struct MetaFile {
    /// What its file name adds to its transcript's file stem.
    pub(crate) suffix: &'static str,
    /// Whether the transcript at a path has one.
    pub(crate) has_one: fn(&Path) -> bool,
    /// Its events, for the transcript at the normalized path the line decoder
    /// reads.
    pub(crate) decode: fn(transcript: &str, source: &str, meta_file: &Value) -> Vec<AgentEvent>,
}

#[cfg(any(feature = "native", feature = "harness"))]
impl MetaFile {
    /// How much of one is read: the cap Claude Code's agent listing, which
    /// places each agent under its parent as this read does, puts on an
    /// `agent-<id>.meta.json` (`JRe` in `XRe`,
    /// `@anthropic-ai/claude-code-darwin-arm64@2.1.332`), not the 64 KiB of
    /// its adopt check (`se`), which gates linking one into another session.
    pub(crate) const MAX_BYTES: usize = 1024 * 1024;

    /// Where the transcript at `transcript` keeps its meta file, if it has one.
    pub(crate) fn path_for(self, transcript: &Path) -> Option<PathBuf> {
        let stem = transcript.file_stem()?.to_str()?;
        (self.has_one)(transcript)
            .then(|| transcript.with_file_name(format!("{stem}{}", self.suffix)))
    }

    /// The transcript whose meta file `file` is, if it is one.
    #[cfg(feature = "harness")]
    pub(crate) fn transcript_of(self, file: &Path) -> Option<PathBuf> {
        let stem = file.file_name()?.to_str()?.strip_suffix(self.suffix)?;
        let transcript = file.with_file_name(format!("{stem}.jsonl"));
        (self.has_one)(&transcript).then_some(transcript)
    }

    /// The meta file `claim`'s transcript at `path` still has to read: none
    /// once read, and none for a transcript without one, which leaves `claim`
    /// read.
    pub(crate) fn unread(
        meta_file: Option<Self>,
        claim: &mut super::first_sight::Registration,
        path: &Path,
    ) -> Option<(Self, PathBuf)> {
        if claim.meta_read {
            return None;
        }
        let file = meta_file.and_then(|s| Some((s, s.path_for(path)?)));
        claim.meta_read = file.is_none();
        file
    }

    /// What `read`, its [`Self::unread`] file's opening [`Self::MAX_BYTES`], sends
    /// for the transcript `transcript`: its events once they hold one whole JSON
    /// value, which leaves `claim` read, and nothing until then.
    pub(crate) fn take(
        self,
        claim: &mut super::first_sight::Registration,
        read: Option<Vec<u8>>,
        transcript: &str,
        source: &str,
    ) -> Vec<AgentEvent> {
        match read.and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok()) {
            Some(value) => {
                claim.meta_read = true;
                (self.decode)(transcript, source, &value)
            }
            None => Vec::new(),
        }
    }
}

/// Derives the opaque session-id string a transcript PATH keys its agent on —
/// what the JSONL watcher's first-sight `SessionStart` carries, and therefore
/// what a hook event must agree with or one session renders as two sprites.
pub type IdDeriver = fn(&Path) -> String;

pub(crate) fn default_id_from_path(p: &Path) -> String {
    normalize_path_key(&p.to_string_lossy())
}

/// What a `.jsonl` FILE under a source's root is, by its PATH: checked after
/// the extension gate, so it classifies files, never directories. The watcher,
/// `harness::Drive` and the recorder each read one through its row's
/// [`PathClassifier`], so all three take the same files the same way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PathKind {
    /// A session's transcript, whose first sight registers its session; a
    /// source where only its content tells adds a `HeadFilter`.
    Session,
    /// Records its CLI writes of other sessions' work (CC's Workflow journal):
    /// tailed and decoded, with no registration of its own.
    Records,
    /// Never walked: a child's transcript its parent's hook registers (grok's),
    /// a second copy of a transcript (Antigravity's `transcript_full.jsonl`), or
    /// a file the CLI itself leaves out of its sessions (omp's advisor).
    Ignored,
}

/// A source's [`PathKind`] for each path.
pub(crate) type PathClassifier = fn(&Path) -> PathKind;

pub(crate) fn every_path_a_session(_p: &Path) -> PathKind {
    PathKind::Session
}

/// Whether a `.jsonl` file's opening bytes hold a session to show. A sibling
/// with a transcript's path shape but a foreign schema (omp's change journal)
/// holds none, nor does a session the CLI runs for itself (codex's reviewer).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HeadVerdict {
    /// It opens the way the source's transcripts do.
    Admits,
    /// Its first deciding record proves it holds none; nothing appended
    /// changes that.
    Refuses,
    /// No deciding record yet (a transcript being born, or a head that could not
    /// be read), so it is judged again on its next walk.
    Undecided,
}

/// How much of a transcript's head a first sight reads, so registration never
/// reads a whole multi-MB transcript.
pub(crate) const HEAD_BYTES: usize = 1 << 20;

/// Judges a file's opening bytes as they were read, up to [`HEAD_BYTES`] of them,
/// so the last line may be torn (see [`HeadVerdict`]).
pub(crate) type HeadFilter = fn(&[u8]) -> HeadVerdict;

/// Narrow a raw JSON integer to a valid POSIX pid: `i32` range AND strictly
/// positive — `kill(0)`/`kill(-n)` target process GROUPS, so a bogus or zero `_pid`
/// would synthesize a phantom exit that flaps a LIVE gateway Down. Every JSON pid
/// ingress rides it; `fd_probe` deliberately does not (kernel-enumerated `pid_t`).
/// `i64` in, so a wild value is a per-entry skip, not a whole-document fail (#831).
pub(crate) fn checked_pid(raw: i64) -> Option<i32> {
    i32::try_from(raw).ok().filter(|&p| p > 0)
}

/// The hook-payload key that carries the agent CLI's pid: a plugin stamps it
/// from inside the CLI, else the shim from its ancestry (`pixtuoid-hook`'s `cli_pid`).
/// Pinned by `each_key_the_shim_stamps_is_the_one_core_reads` to the shim's copy.
#[doc(hidden)]
pub const PID_STAMP: &str = "_pid";

pub(crate) fn extract_top_level_cwd(v: &Value) -> Option<PathBuf> {
    v.get("cwd").and_then(Value::as_str).map(PathBuf::from)
}

/// The directory a subagent's transcript nests in under its parent's:
/// `<parent>/subagents/<child>.jsonl`.
pub(crate) const SUBAGENTS_DIR: &str = "subagents";

/// How many components a subagent's transcript lies below its
/// [`SUBAGENTS_DIR`]: its own name, or a Workflow run's `workflows/<run>/` and
/// its name ([`classify_path`](crate::source::claude_code::classify_path)).
const BELOW_SUBAGENTS: [usize; 2] = [1, 3];

/// Where `path`'s own `subagents` dir sits among its components: the nearest
/// one over the file, at a depth [`BELOW_SUBAGENTS`] allows. Matched as a whole
/// COMPONENT (never a substring), so a project dir merely *containing* the word
/// (`subagents-paper`) is none, and so Windows backslash paths match too; an
/// ancestor of the config dir that happens to be named so is none either.
fn subagents_dir(path: &Path) -> Option<(usize, Vec<&std::ffi::OsStr>)> {
    let parts: Vec<&std::ffi::OsStr> = path.components().map(|c| c.as_os_str()).collect();
    let at = parts.iter().rposition(|c| *c == SUBAGENTS_DIR)?;
    BELOW_SUBAGENTS
        .contains(&(parts.len() - 1 - at))
        .then_some((at, parts))
}

/// Whether a transcript path is a CC subagent transcript ([`subagents_dir`]).
pub(crate) fn is_subagent_path(path: &Path) -> bool {
    subagents_dir(path).is_some()
}

/// Detect a CC subagent by its `subagents` dir ([`subagents_dir`]) and link it
/// to its parent via the directory component immediately before it
/// (`<parent-uuid>`). That UUID equals the parent's own id, so the link resolves
/// even when the subagent transcript lands under a DIFFERENT project dir than
/// the parent (a git-worktree cwd-split). CC-layout-specific.
pub(crate) fn detect_parent_id(path: &Path, source: &str) -> Option<AgentId> {
    let (at, parts) = subagents_dir(path)?;
    let uuid = parts.get(at.checked_sub(1)?)?.to_str()?;
    Some(AgentId::from_parts(source, uuid))
}

/// `"{prefix}·{basename}"` from a working directory, or `None` when `cwd` has no
/// final component (empty / the filesystem root). The cwd is untrusted
/// transcript/hook content and a slashless crafted value makes the WHOLE string the
/// basename, so the cap lands here, once for every label a cwd names.
pub(crate) fn cwd_basename_label(prefix: &str, cwd: &Path) -> Option<String> {
    let base = cwd.file_name().and_then(|n| n.to_str())?;
    Some(crate::state::SlotLabel::join(
        prefix,
        &ellipsize(base, MAX_DECODED_FIELD_CHARS),
    ))
}

/// The registered 2-char display prefix for `source`, or the raw source name
/// when it has no row — the single authority, so no label hardcodes a prefix
/// that could drift from the registry.
pub(crate) fn label_prefix_for(source: &str) -> &str {
    crate::source::registry::descriptor_for(source)
        .map(|d| d.label_prefix)
        .unwrap_or(source)
}

/// An argument a tool call's target is read from, by what it holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TargetKey {
    /// A path, shown by its last part, since a target too long to show loses
    /// its end.
    Path(&'static str),
    /// Any other text, shown from its start.
    Text(&'static str),
}

impl TargetKey {
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Path(name) | Self::Text(name) => name,
        }
    }

    /// The part of `value`, this key's, that a call's target holds.
    pub(crate) fn shown(self, value: &str) -> &str {
        match self {
            // `.`, `..` and `/` have no last part.
            Self::Path(_) => Path::new(value)
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or(value),
            Self::Text(_) => value,
        }
    }
}

/// The names one CLI gives its tools and their arguments, exactly as its wire
/// spells them: its registry row's `tools`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Tools {
    /// The tools whose call holds until a person answers, where no event the
    /// decoder reads reports that wait: it raises the wait through [`asked`].
    pub(crate) asking: &'static [&'static str],
    /// The tools of kind [`ToolKind::Edit`].
    pub(crate) edit: &'static [&'static str],
    /// The tools of kind [`ToolKind::Read`].
    pub(crate) read: &'static [&'static str],
    /// The tools of kind [`ToolKind::Search`].
    pub(crate) search: &'static [&'static str],
    /// The tools of kind [`ToolKind::Shell`], codex's `CODE_MODE_TOOL` among them.
    pub(crate) shell: &'static [&'static str],
    /// The arguments a call's target is read from, in priority order: what
    /// tells two calls of a tool apart comes first, as a search's pattern does
    /// before its path. Empty where the decoder reads none by key.
    pub(crate) targets: &'static [TargetKey],
}

impl Tools {
    fn kind(&self, tool: &str) -> ToolKind {
        [
            (self.edit, ToolKind::Edit),
            (self.read, ToolKind::Read),
            (self.search, ToolKind::Search),
            (self.shell, ToolKind::Shell),
        ]
        .into_iter()
        .find(|(names, _)| names.contains(&tool))
        .map_or(ToolKind::Other, |(_, kind)| kind)
    }
}

/// The first key in `keys` (priority order) whose value on `args` is a
/// [`non_blank`] string, and that value.
pub(crate) fn first_target<'a>(
    args: &'a Value,
    keys: &[TargetKey],
) -> Option<(TargetKey, &'a str)> {
    let m = args.as_object()?;
    keys.iter().find_map(|&k| {
        let value = m.get(k.name())?.as_str().and_then(non_blank)?;
        Some((k, value))
    })
}

/// `s` unless it is empty or whitespace: a model can leave an optional tool
/// argument blank, and a blank target names nothing.
pub(crate) fn non_blank(s: &str) -> Option<&str> {
    (!s.trim().is_empty()).then_some(s)
}

/// What a transcript tail says about when its SESSION last wrote — the per-source
/// refinement of the file mtime the first-sight gate used to trust outright. Three
/// states, `non_exhaustive` while unpublished because a fourth is plausible.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TailActivity {
    /// Newest agent-activity line in the tail, epoch seconds.
    At(u64),
    /// The tail parses and NONE of it is agent activity — positive evidence the
    /// recent bytes were not the session writing.
    SidecarOnly,
    /// No verdict: no probe supplied, nothing parseable, or activity lines with no
    /// readable stamp. The gate keeps mtime's answer.
    Unknown,
}

/// Every line of a tail-scan window that parses as JSON, an unterminated last
/// one included; empty, torn and non-JSON lines are dropped.
#[cfg(any(feature = "native", test))]
pub(crate) fn parsed_tail_lines(tail: &[u8]) -> impl Iterator<Item = Value> + '_ {
    crate::source::admit::lines(tail).filter_map(|line| serde_json::from_str(line.ok()?).ok())
}

/// An [RFC 3339](https://www.rfc-editor.org/rfc/rfc3339#section-5.6) stamp →
/// epoch seconds; every caller treats `None` as "no information".
#[cfg(any(feature = "native", test))]
pub(crate) fn rfc3339_to_epoch_secs(s: &str) -> Option<u64> {
    rfc3339_to_epoch(s).map(|d| d.as_secs())
}

/// [`rfc3339_to_epoch_secs`] with the fraction kept, to the nanosecond.
#[cfg(any(feature = "native", feature = "harness", test))]
pub(crate) fn rfc3339_to_epoch(s: &str) -> Option<std::time::Duration> {
    let t: jiff::Timestamp = rfc3339_date_time(s)?.parse().ok()?;
    Some(std::time::Duration::new(
        u64::try_from(t.as_second()).ok()?,
        u32::try_from(t.subsec_nanosecond()).ok()?,
    ))
}

/// `s` for jiff's parser when it has RFC 3339's `date-time` shape
/// (<https://www.rfc-editor.org/rfc/rfc3339#section-5.6>): that parser
/// reads Temporal's wider grammar (jiff 1.0.2 `src/fmt/temporal/mod.rs:1-56`)
/// (no seconds, a comma fraction, a `[zone]` annotation, `+0200`, `+02:00:30`),
/// so the shape is held here and jiff checks the ranges.
#[cfg(any(feature = "native", feature = "harness", test))]
fn rfc3339_date_time(s: &str) -> Option<std::borrow::Cow<'_, str>> {
    /// `full-date`, the separator and `partial-time` up to its seconds: `9` is
    /// any digit, and §5.6's NOTE lets a space stand for the `T`.
    const HEAD: &[u8] = b"9999-99-99T99:99:99";
    /// jiff refuses a fraction digit past the nanosecond (`src/fmt/util.rs:761-765`),
    /// which is cut instead: it is no reason to drop the stamp.
    const NANOSECOND_DIGITS: usize = 9;
    let head = s.as_bytes().get(..HEAD.len())?;
    let head_fits = HEAD.iter().zip(head).all(|(&want, &got)| match want {
        b'9' => got.is_ascii_digit(),
        b'T' => matches!(got, b'T' | b't' | b' '),
        _ => got == want,
    });
    if !head_fits {
        return None;
    }
    let rest = &s[HEAD.len()..];
    let (digits, offset) = match rest.strip_prefix('.') {
        Some(fraction) => {
            let digits = fraction.bytes().take_while(u8::is_ascii_digit).count();
            if digits == 0 {
                return None;
            }
            (digits, &fraction[digits..])
        }
        None => (0, rest),
    };
    /// RFC 3339's `time-hour` ends at 23
    /// (<https://www.rfc-editor.org/rfc/rfc3339#section-5.6>), where jiff's offset
    /// hours run to 25 (jiff-core 1.0.1 `src/bounds.rs:277`).
    const OFFSET_HOUR_END: [u8; 2] = *b"24";
    let offset_fits = match *offset.as_bytes() {
        [b'Z' | b'z'] => true,
        [b'+' | b'-', h1, h2, b':', m1, m2] => {
            [h1, h2, m1, m2].iter().all(u8::is_ascii_digit) && [h1, h2] < OFFSET_HOUR_END
        }
        _ => false,
    };
    if !offset_fits {
        return None;
    }
    Some(if digits <= NANOSECOND_DIGITS {
        std::borrow::Cow::Borrowed(s)
    } else {
        let kept = HEAD.len() + ".".len() + NANOSECOND_DIGITS;
        std::borrow::Cow::Owned(format!("{}{offset}", &s[..kept]))
    })
}

/// The key the shim stamps with the CLI whose hook ran it. Pinned by
/// `each_key_the_shim_stamps_is_the_one_core_reads` to the shim's copy.
pub const SOURCE_STAMP: &str = "_pixtuoid_source";

/// The key the shim stamps with when it forwarded the payload, in
/// milliseconds since the epoch. Pinned by
/// `each_key_the_shim_stamps_is_the_one_core_reads` to the shim's copy.
#[doc(hidden)]
pub const FORWARDED_AT_STAMP: &str = "_shim_ts_ms";

/// Every key the shim stamps on a hook payload.
#[doc(hidden)]
pub const SHIM_STAMPS: [&str; 3] = [FORWARDED_AT_STAMP, SOURCE_STAMP, PID_STAMP];

/// The CLI a hook payload belongs to — read ONLY from the shim-owned
/// [`SOURCE_STAMP`]. CC's public `source` field carries the SessionStart REASON
/// (startup/resume/clear/compact), so reading it would namespace the agent under
/// "startup" and split it from the claude-code-keyed tool/JSONL/SessionEnd events:
/// an un-reapable ghost.
pub(crate) fn hook_source(obj: &serde_json::Map<String, Value>) -> Option<&str> {
    non_empty(obj, SOURCE_STAMP)
}

/// A test payload as the object a decoder reads.
#[cfg(test)]
pub(crate) fn test_obj(v: &Value) -> &crate::source::registry::HookObject {
    v.as_object().expect("a test payload is an object")
}

/// A test payload decoded as `source`'s, through the entry every payload takes.
#[cfg(test)]
pub(crate) fn test_decode(source: &str, v: &Value) -> DecodeResult<Vec<AgentEvent>> {
    let mut stamped = v.clone();
    stamped[SOURCE_STAMP] = Value::from(source);
    decode_hook_payload(stamped)
}

/// Payloads that decode to NOTHING, quietly: a DAEMON source's, which ride the
/// sibling presence channel and carry no `hook_event_name` at all, and those its
/// row says were cross-fired ([`CrossFire`](crate::source::registry::CrossFire)).
fn decodes_to_nothing(
    source: &str,
    obj: &serde_json::Map<String, Value>,
    desc: Option<&'static crate::source::registry::SourceDescriptor>,
) -> bool {
    let Some(desc) = desc else {
        return false;
    };
    if desc.is_daemon() {
        return true;
    }
    let is_cross_fired = desc
        .hook()
        .and_then(HookDecoding::cross_fired)
        .is_some_and(|fired_by_another| fired_by_another(obj));
    if is_cross_fired {
        tracing::trace!(source, "dropping a cross-fired hook payload");
    }
    is_cross_fired
}

/// `obj`'s string field `key`, `None` when absent or EMPTY: an empty id or
/// name keys nothing.
pub(crate) fn non_empty<'a>(obj: &'a serde_json::Map<String, Value>, key: &str) -> Option<&'a str> {
    obj.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

/// A required key `read` finds, breadcrumbed under `event` when it finds none.
/// One spelling of the key serves the read and the report, so a renamed key
/// can't leave the report naming the old one. Only for an event we've committed
/// to decoding: on a transcript line's type read a missing value just means "a
/// line we ignore", and breadcrumbing those would flood.
pub(crate) fn required<T>(
    source: &str,
    event: &str,
    key: &'static str,
    read: impl FnOnce(&'static str) -> Option<T>,
) -> Option<T> {
    let found = read(key);
    if found.is_none() {
        super::drift::missing_field(source, event, key);
    }
    found
}

/// [`required`] for a key whose absence fails the decode, from the same one
/// spelling: the breadcrumb and the error name `context`, the event the key
/// belongs to, unless it is the payload's own.
pub(crate) fn required_or_err<T>(
    source: &str,
    context: Option<&str>,
    key: &'static str,
    read: impl FnOnce(&'static str) -> Option<T>,
) -> DecodeResult<T> {
    required(source, context.unwrap_or(PAYLOAD), key, read)
        .ok_or_else(|| DecodeError::missing(source, context, key))
}

/// What a decode error or breadcrumb names a field of the payload itself by.
const PAYLOAD: &str = "payload";

/// The hook field naming the root session.
const SESSION_ID: &str = "session_id";

/// Where a CC-shaped payload names its event and session, for the shared arms.
pub(crate) const SHARED_ENVELOPE: Envelope = Envelope {
    event_field: HOOK_EVENT_NAME,
    session_field: SessionField {
        within: None,
        field: SESSION_ID,
    },
};

/// A hook's `tool_name`, the key a request binds its pending calls by, so the
/// pre-use and the prompt derive it alike; its absence is drift.
pub(crate) fn hook_tool_name(
    obj: &serde_json::Map<String, Value>,
    source: &str,
    event: &str,
) -> Option<String> {
    required(source, event, "tool_name", |k| non_empty(obj, k))
        .map(|n| ellipsize(n, MAX_DECODED_FIELD_CHARS))
}

/// The per-call id's wire name on `desc`'s hooks: its row's
/// [`ToolIdKey`](crate::source::registry::ToolIdKey), `tool_use_id` for a row
/// with no shared arms.
pub(crate) fn hook_tool_id_key(
    desc: Option<&'static crate::source::registry::SourceDescriptor>,
) -> &'static str {
    match desc.and_then(|d| d.hook()) {
        Some(crate::source::registry::HookDecoding::Shared { tool_id_key, .. }) => *tool_id_key,
        _ => crate::source::registry::ToolIdKey::ToolUse,
    }
    .wire_name()
}

/// The identity context a hook arm attaches ahead of an event that may be its
/// session's first sight (an activity event or a turn end). `cwd` is on the
/// wire for CC tool hooks but absent on e.g. Codex `PermissionRequest` — absent
/// or empty maps to `None`, so the reducer's cwd-less registration path
/// (bare-prefix label, reap-exempt) applies.
pub(crate) fn hook_identity(
    agent_id: AgentId,
    source: &str,
    session_id: &str,
    obj: &serde_json::Map<String, Value>,
) -> AgentEvent {
    AgentEvent::identity(
        agent_id,
        source,
        session_id,
        non_empty(obj, "cwd").map(std::path::PathBuf::from),
    )
}

/// Decode one hook payload into the event sequence the reducer applies.
///
/// The shared tool/permission arms (PreToolUse / PostToolUse / PermissionRequest)
/// lead with an [`AgentEvent::Identity`] carrying
/// source/session_id/cwd (#221), the claim an unknown id registers from; the
/// shared lifecycle arms do NOT: SessionStart carries identity, an end for an
/// unknown id proves nothing, and on `Stop` an `Identity` would re-create a CC
/// child past its cascade. A source's own arms set their own. Whichever arm
/// decodes it, each start of a source whose hooks name its pid gets one more
/// behind it (`pid_carrier`).
/// A payload without a [`SOURCE_STAMP`] names no CLI and decodes to no events.
///
/// # Errors
///
/// If the payload is not an object, names no event or an unsupported one, or
/// its arm rejects it, a missing or empty session key included.
pub fn decode_hook_payload(v: Value) -> DecodeResult<Vec<AgentEvent>> {
    decode_hook_object(hook_object(&v)?)
}

/// The one object gate for a hook payload, shared by the listener and [`decode_hook_payload`].
pub(crate) fn hook_object(v: &Value) -> DecodeResult<&crate::source::registry::HookObject> {
    v.as_object()
        .ok_or_else(|| DecodeError::not_an_object("hook"))
}

/// A hook payload as a source's arms get it, its event already read.
#[doc(hidden)]
#[derive(Debug, Clone, Copy)]
pub struct Hook<'a> {
    pub(crate) obj: &'a crate::source::registry::HookObject,
    /// The source its stamp names, which need not be a registry row's.
    pub(crate) source: &'a str,
    pub(crate) event: &'a str,
    pub(crate) session_field: SessionField,
}

impl<'a> Hook<'a> {
    /// `obj` as `source`'s payload, refused when `envelope` finds no event.
    fn read(
        obj: &'a crate::source::registry::HookObject,
        source: &'a str,
        envelope: Envelope,
    ) -> DecodeResult<Self> {
        let event = required_or_err(source, None, envelope.event_field, |k| non_empty(obj, k))?;
        Ok(Self {
            obj,
            source,
            event,
            session_field: envelope.session_field,
        })
    }

    /// The session the payload names, refused when missing or EMPTY: an empty
    /// id keys no session. An arm reads it only where it uses it, as its key or
    /// a child's parent: a CC-shaped `SubagentStop` keys on the child alone, so a
    /// wire that leaves it off there costs nothing.
    pub(crate) fn session(&self) -> DecodeResult<&'a str> {
        let SessionField { within, field } = self.session_field;
        required_or_err(self.source, Some(self.event), field, |k| match within {
            Some(holder) => non_empty(self.obj.get(holder)?.as_object()?, k),
            None => non_empty(self.obj, k),
        })
    }
}

/// [`decode_hook_payload`] past its object gate.
pub(crate) fn decode_hook_object(
    obj: &crate::source::registry::HookObject,
) -> DecodeResult<Vec<AgentEvent>> {
    let Some(source) = hook_source(obj) else {
        // Not `warn!`: a hook that carries no stamp fires once per tool call.
        tracing::debug!(event = ?obj.get(HOOK_EVENT_NAME), "unstamped hook payload dropped");
        return Ok(vec![]);
    };
    let desc = crate::source::registry::descriptor_for(source);
    if decodes_to_nothing(source, obj, desc) {
        return Ok(vec![]);
    }
    let decoding = desc.and_then(|d| d.hook());
    let hook = Hook::read(obj, source, envelope_of(decoding))?;
    let decoded = match decoding {
        Some(HookDecoding::ClaimsAll { decode, .. }) => decode(&hook)?,
        Some(HookDecoding::Shared { extend, .. }) => match extend(&hook)? {
            None => shared_hook_arms(&hook, desc)?,
            claimed => claimed,
        },
        None => shared_hook_arms(&hook, desc)?,
    };
    let evs = decoded.ok_or_else(|| refuse_unknown_event(&hook))?;
    if !desc.is_some_and(|d| d.focus_channel().stamps_focus_pid()) {
        return Ok(evs);
    }
    Ok(evs
        .into_iter()
        .flat_map(|ev| {
            let carrier = pid_carrier(&ev);
            std::iter::once(ev).chain(carrier)
        })
        .collect())
}

/// The `Identity` that goes behind `ev` where it is a start: the listener stamps
/// a focus pid onto an `Identity` alone, so without it a click finds no pid until
/// the session's next `Identity`. Behind, since the reducer refuses one for a
/// session that has just ended until its start brings it back.
fn pid_carrier(ev: &AgentEvent) -> Option<AgentEvent> {
    let AgentEvent::SessionStart {
        agent_id,
        source,
        session_id,
        cwd,
        ..
    } = ev
    else {
        return None;
    };
    let cwd = (!cwd.as_os_str().is_empty()).then(|| cwd.clone());
    Some(AgentEvent::identity(*agent_id, source, session_id, cwd))
}

/// Where `decoding`'s payloads name their event and session: an unregistered
/// source's take the shared arms', so they are CC-shaped.
fn envelope_of(decoding: Option<&HookDecoding>) -> Envelope {
    decoding.map_or(SHARED_ENVELOPE, HookDecoding::envelope)
}

/// A test payload as `source`'s arms are handed it.
#[cfg(test)]
pub(crate) fn test_hook<'a>(source: &'a str, v: &'a Value) -> Hook<'a> {
    let decoding = crate::source::registry::descriptor_for(source).and_then(|d| d.hook());
    Hook::read(test_obj(v), source, envelope_of(decoding)).expect("a test payload names its event")
}

/// The refusal of an event no arm lists.
pub(crate) fn refuse_unknown_event(hook: &Hook<'_>) -> DecodeError {
    super::drift::unknown_event(hook.source, hook.event);
    DecodeError::unsupported(hook.source, hook.event)
}

/// The shared CC-shaped arms, for every source whose row has no claiming decoder.
/// `UserPromptSubmit` ALSO emits `SessionStart` (idempotent in the reducer) because
/// some Codex tools fire no tool hook (codex's `decode_call_hook`).
pub(crate) fn shared_hook_arms(
    hook: &Hook<'_>,
    desc: Option<&'static crate::source::registry::SourceDescriptor>,
) -> DecodeResult<Option<Vec<AgentEvent>>> {
    let Hook {
        obj, source, event, ..
    } = *hook;
    let session_id = hook.session()?;
    let agent_id = AgentId::from_parts(source, session_id);
    let tool_id_key = hook_tool_id_key(desc);
    let start = || AgentEvent::SessionStart {
        agent_id,
        source: source.to_string(),
        session_id: session_id.to_string(),
        cwd: obj.get("cwd").and_then(|s| s.as_str()).unwrap_or("").into(),
        parent_id: None,
    };
    // Beside a transcript, the hook's stands in until the transcript names one.
    let hook_model = |model: Option<&str>| {
        if desc.is_some_and(|d| d.line_decoder().is_some()) {
            AgentEvent::model_hint(agent_id, model)
        } else {
            AgentEvent::model_info(agent_id, model, None)
        }
    };

    Ok(Some(match event {
        // Of CC's `SessionStart` `model`, "Claude Code doesn't always include it"
        // (<https://code.claude.com/docs/en/hooks#common-input-fields>). A codex
        // prompt's `model` is its turn's (`codex-rs/core/src/hook_runtime.rs:723`),
        // so an `ephemeral` thread, which "should not be materialized on disk"
        // (`codex-rs/app-server-protocol/src/protocol/v2/thread_data.rs:228`,
        // both at rust-v0.172.0), follows a switch by it. The JSONL rollout stays
        // the system of record for Codex tool activity.
        "SessionStart" | "UserPromptSubmit" => {
            let mut evs = vec![start()];
            evs.extend(hook_model(non_empty(obj, "model")));
            evs
        }
        // "use a PostModelSwitch hook to follow the model as it changes during a
        // session" (<https://code.claude.com/docs/en/hooks#common-input-fields>):
        // a session with no transcript has no other way. `requested_model` may be
        // an alias or null (<https://code.claude.com/docs/en/hooks#premodelswitch-input>).
        "PostModelSwitch" => {
            let model = required(source, event, "to_model", |k| non_empty(obj, k));
            hook_model(model).into_iter().collect()
        }
        "PreToolUse" => {
            let tool_name = hook_tool_name(obj, source, event);
            let tool_use_id = non_empty(obj, tool_id_key).map(String::from);
            // Named ahead of its item: a permission prompt names only the
            // tool (`claude_code/fixtures/permission-hermetic`), so the request
            // binds the calls pending under that name.
            let pending = tool_use_id.clone().map(|call| AgentEvent::ToolUsePending {
                agent_id,
                tool_use_id: call,
                tool_name: tool_name.clone(),
                turn: None,
            });
            let tool = tool_name.as_deref().unwrap_or_default();
            let keys = RequestKeys::ended_by(tool_use_id.as_deref());
            let wait = asked(source, agent_id, tool, keys, None);
            let mut evs = vec![hook_identity(agent_id, source, session_id, obj)];
            evs.extend(pending);
            evs.push(AgentEvent::ToolUseStart {
                agent_id,
                tool_use_id,
                detail: Some(make_tool_detail(source, tool, obj.get("tool_input"))),
                copy_id: None,
            });
            evs.extend(wait);
            evs
        }
        // A failed call fires PostToolUseFailure in PostToolUse's place
        // (<https://code.claude.com/docs/en/hooks#posttoolusefailure>;
        // `packages/agent-core-v2/src/features/externalHooks/agent/agentExternalHooksService.ts:616-631`
        // at `@moonshot-ai/kimi-code@2.12.0`), and a call auto mode denies,
        // which never runs, PermissionDenied
        // (<https://code.claude.com/docs/en/hooks#permissiondenied>).
        "PostToolUse" | "PostToolUseFailure" | "PermissionDenied" => {
            let tool_use_id = non_empty(obj, tool_id_key).map(String::from);
            vec![
                hook_identity(agent_id, source, session_id, obj),
                AgentEvent::ToolUseEnd {
                    agent_id,
                    tool_use_id,
                },
            ]
        }
        // The prompt names its tool, and kimi's its call too
        // (`kimi/fixtures/permission-hermetic`); an empty name binds nothing.
        "PermissionRequest" => vec![
            hook_identity(agent_id, source, session_id, obj),
            AgentEvent::user_action_request(
                agent_id,
                Some("permission".into()),
                RequestKeys {
                    tool_use_id: non_empty(obj, tool_id_key).map(String::from),
                    tool_name: hook_tool_name(obj, source, event),
                    ..RequestKeys::default()
                },
            ),
        ],
        // Stop ends a turn, not the session: it fires per turn
        // (https://code.claude.com/docs/en/hooks#hook-lifecycle), kimi's on each
        // completed turn's end
        // (`packages/agent-core-v2/src/features/externalHooks/agent/agentExternalHooksService.ts:680-703`
        // at `@moonshot-ai/kimi-code@2.12.0`).
        "Stop" => vec![AgentEvent::turn_end(agent_id)],
        "SessionEnd" => vec![AgentEvent::SessionEnd {
            agent_id,
            as_child: false,
        }],
        // SubagentStart/Stop change the event's SUBJECT to the child AgentId, which
        // these session-keyed arms cannot express: the source's own arms do.
        _ => return Ok(None),
    }))
}

/// The hook field naming the event.
pub(crate) const HOOK_EVENT_NAME: &str = "hook_event_name";

/// The hook field naming the subagent that fired an event.
pub(crate) const SUBAGENT_ID: &str = "agent_id";

/// An event a subagent fired, which names it in `agent_id` beside its root's
/// `session_id` (`claude_code/fixtures/subagent-hermetic`,
/// `codex/fixtures/subagent-hermetic`), decoded as the subagent's own session:
/// `child_session` maps the wire's `agent_id` to that session's id, and a start
/// it decodes to is parented on the root. An event naming no subagent declines
/// (`Ok(None)`).
pub(crate) fn subagent_fired(
    hook: &Hook<'_>,
    child_session: impl Fn(&str) -> String,
) -> DecodeResult<Option<Vec<AgentEvent>>> {
    let Some(agent) = non_empty(hook.obj, SUBAGENT_ID) else {
        return Ok(None);
    };
    let desc = crate::source::registry::descriptor_for(hook.source);
    let mut own = hook.obj.clone();
    own.insert(SESSION_ID.into(), Value::from(child_session(agent)));
    let mut evs = shared_hook_arms(&Hook { obj: &own, ..*hook }, desc)?
        .ok_or_else(|| refuse_unknown_event(hook))?;
    for e in &mut evs {
        if let AgentEvent::SessionStart { parent_id, .. } = e {
            // Read for a start alone: no other arm names the root. A child an
            // `Identity` registers is left unlinked here, by which the reducer
            // tells its delayed start from its next turn's
            // (`an_identity_first_subagent_is_not_revived_by_its_delayed_start`).
            // Kimi's decoder links each child itself, so a drawn child's start that
            // lands after its own end reads as that child's next turn.
            *parent_id = hook
                .session()
                .ok()
                .map(|root| AgentId::from_parts(hook.source, root));
        }
    }
    Ok(Some(evs))
}

/// The subagent a CC-shaped SubagentStart/Stop names in `agent_id` (the
/// recordings [`subagent_fired`] cites), refused when missing or empty:
/// declined, the entry would refuse the event as unknown.
pub(crate) fn subagent_id<'a>(hook: &Hook<'a>) -> DecodeResult<&'a str> {
    required_or_err(hook.source, Some(hook.event), SUBAGENT_ID, |k| {
        non_empty(hook.obj, k)
    })
}

/// A CC-shaped SubagentStart: the subagent's own session, which `child_session`
/// maps the wire's `agent_id` to, started parented on the root.
pub(crate) fn subagent_start(
    hook: &Hook<'_>,
    child_session: fn(&str) -> String,
) -> DecodeResult<Vec<AgentEvent>> {
    let child = child_session(subagent_id(hook)?);
    let parent = hook.session()?;
    Ok(vec![AgentEvent::SessionStart {
        agent_id: AgentId::from_parts(hook.source, &child),
        source: hook.source.to_string(),
        session_id: child,
        cwd: hook
            .obj
            .get("cwd")
            .and_then(|s| s.as_str())
            .unwrap_or("")
            .into(),
        parent_id: Some(AgentId::from_parts(hook.source, parent)),
    }])
}

/// The dispatch tool's current NAME, renamed from `Task` in CC v2.1.63 with no
/// announcement. `Workflow` (CC's fleet dispatcher) is DELIBERATELY not a second
/// entry: its children fire no per-agent tool_use, so one months-long Task in
/// flight would sweep-EXEMPT every FINISHED fleet subagent until the workflow ends —
/// worse desk starvation than the gap. A fleet agent registers on its `SubagentStart`
/// and ends on its run's journal record
/// ([`classify_path`](crate::source::claude_code::classify_path)).
pub(crate) const DISPATCH_TOOL: &str = "Agent";

/// The name of a tool its line doesn't name.
pub(crate) const UNNAMED_TOOL: &str = "?";

/// The detail for one tool call. The subagent dispatch is detected SEMANTICALLY, by
/// the PRESENCE of a `subagent_type` input field — presence, not value, so a renamed
/// tool emitting `subagent_type: null` is still caught AND still breadcrumbs the
/// drift. The reducer keys Delegating on `is_task()`, so a missed dispatch
/// silently disables it.
pub(crate) fn make_tool_detail(source: &str, tool_name: &str, input: Option<&Value>) -> ToolDetail {
    let has_subagent_type = input.and_then(|v| v.get("subagent_type")).is_some();
    let known_name = tool_name == DISPATCH_TOOL;
    if has_subagent_type || known_name {
        if has_subagent_type && !known_name {
            super::drift::unknown_dispatch(source, tool_name);
        }
        ToolDetail::Task
    } else {
        generic_keyed_detail(source, tool_name, input)
    }
}

/// The wait a call of `tool` opens, where the source's row lists the tool. The
/// call's end answers it, so `keys` names the call.
pub(crate) fn asked(
    source: &str,
    agent_id: AgentId,
    tool: &str,
    keys: RequestKeys,
    why: Option<&str>,
) -> Option<AgentEvent> {
    crate::source::registry::descriptor_for(source)?
        .asks(tool)
        .then(|| {
            AgentEvent::user_action_request(
                agent_id,
                Some(ellipsize(why.unwrap_or(tool), MAX_DECODED_FIELD_CHARS)),
                keys,
            )
        })
}

/// The resume an approval of `call` brings: none where the source's row lists
/// `tool`, since that call only now asks, and its wait lasts until its end.
pub(crate) fn approved(
    source: &str,
    agent_id: AgentId,
    tool: Option<&str>,
    call: String,
) -> Option<AgentEvent> {
    let row = crate::source::registry::descriptor_for(source);
    let asks = row.zip(tool).is_some_and(|(row, tool)| row.asks(tool));
    (!asks).then_some(AgentEvent::UserActionResolved {
        agent_id,
        by: Resolution::Approved(call),
    })
}

/// The format-agnostic Generic-tool detail, shared by every source's
/// `*_tool_detail` so the cap policy can't drift between them: `tool` is capped
/// at [`MAX_DECODED_FIELD_CHARS`], `target` at [`MAX_TOOL_TARGET_CHARS`]. A
/// blank `tool`, what a decoder passes for a missing one, reads [`UNNAMED_TOOL`].
/// Its kind is `source`'s row's to say ([`Tools`]).
pub(crate) fn generic_tool_detail(source: &str, tool: &str, target: Option<&str>) -> ToolDetail {
    let tool = non_blank(tool).unwrap_or(UNNAMED_TOOL);
    ToolDetail::Generic {
        kind: tool_kind(source, tool),
        tool: ellipsize(tool, MAX_DECODED_FIELD_CHARS).into(),
        target: target
            .and_then(non_blank)
            .map(|t| ellipsize(t, MAX_TOOL_TARGET_CHARS).into()),
    }
}

/// [`generic_tool_detail`] on the target `args` holds under one of the keys
/// `source`'s row lists ([`Tools`]).
pub(crate) fn generic_keyed_detail(source: &str, tool: &str, args: Option<&Value>) -> ToolDetail {
    let keys = tools_of(source).map_or(&[][..], |tools| tools.targets);
    let target = args.and_then(|a| first_target(a, keys));
    generic_tool_detail(source, tool, target.map(|(key, value)| key.shown(value)))
}

/// The kind of work `source`'s tool `tool` does ([`Tools`]).
pub(crate) fn tool_kind(source: &str, tool: &str) -> ToolKind {
    tools_of(source).map_or(ToolKind::Other, |tools| tools.kind(tool))
}

fn tools_of(source: &str) -> Option<&'static Tools> {
    crate::source::registry::descriptor_for(source)?.tools()
}

/// Tighter cap for the tool-target descriptor (the `: file/cmd` suffix on a
/// Generic tool display) — a glanceable fragment, not a full field.
pub(crate) const MAX_TOOL_TARGET_CHARS: usize = 40;

/// Cap for content-derived strings that become slot state ([`AgentEvent::UserActionRequest`] reason,
/// Rename label) — generous against every legitimate value, tight against a
/// crafted ~1 MiB hook/transcript line: every TUI display site is individually
/// bounded, but the headless summary line is not, and the uncapped value would
/// sit in `AgentSlot` for the session's lifetime either way.
#[doc(hidden)]
pub const MAX_DECODED_FIELD_CHARS: usize = 80;

/// What `ellipsize` ends a capped value with.
#[doc(hidden)]
pub const ELLIPSIS: char = '\u{2026}';

/// Make an untrusted wire value safe to DISPLAY: strip control characters, then cap
/// at [`MAX_DECODED_FIELD_CHARS`]. For the HUMAN sinks that are NOT cell buffers —
/// the [`super::drift`] breadcrumbs and [`DecodeError`]'s wire strings, which
/// reach stderr under whatever `tracing` subscriber the host installs — and for
/// Jcode's decoded fields and what a [`crate::remote`] line brings into a scene.
pub(crate) fn display_safe(s: &str) -> String {
    let stripped: String = s.chars().filter(|c| !is_terminal_unsafe(*c)).collect();
    ellipsize(&stripped, MAX_DECODED_FIELD_CHARS)
}

/// A character that can drive a terminal or reorder the text it shows: what
/// terminal egress strips, or escapes in log fields.
#[doc(hidden)]
pub fn is_terminal_unsafe(c: char) -> bool {
    c.is_control() || is_bidi_control(c)
}

/// The Unicode Bidi_Control characters — category Cf, so `char::is_control` (Cc
/// only) misses them while they REORDER displayed text in a terminal: exactly the
/// gap the "Trojan Source" class (CVE-2021-42574) rides, where a value renders
/// differently from its bytes. In range order: ALM; LRM, RLM; LRE, RLE, PDF, LRO,
/// RLO; LRI, RLI, FSI, PDI.
fn is_bidi_control(c: char) -> bool {
    matches!(
        c,
        '\u{061C}'
            | '\u{200E}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2066}'..='\u{2069}'
    )
}

pub(crate) fn ellipsize(s: &str, max_chars: usize) -> String {
    let mut out: String = s.chars().take(max_chars).collect();
    if s.chars().count() > max_chars {
        out.push(ELLIPSIS);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parsed_tail_lines_yields_only_parseable_lines() {
        // Any bytes: a torn leading line, CRLF terminators, and empty or torn
        // segments.
        let tail = b"3,\"torn\":tru\n{\"type\":\"a\"}\n{\"type\":\"b\"}\r\n\n{\"type\":\"c\"}";
        let kinds: Vec<String> = parsed_tail_lines(tail)
            .filter_map(|v| v.get("type").and_then(|t| t.as_str()).map(str::to_owned))
            .collect();
        assert_eq!(
            kinds,
            ["a", "b", "c"],
            "an unterminated last line parses too"
        );
        assert_eq!(
            parsed_tail_lines(b"").count(),
            0,
            "empty tail yields nothing"
        );
        assert_eq!(
            parsed_tail_lines(b"not json at all\n").count(),
            0,
            "non-JSON lines are skipped, never panic",
        );
    }

    #[test]
    fn detect_parent_id_derives_grandparent_transcript_key() {
        let parent: PathBuf = ["projects", "x", "abc123"].iter().collect();
        let p = parent.join("subagents").join("agent-1.jsonl");
        let expected = AgentId::from_parts("claude-code", "abc123");
        assert_eq!(detect_parent_id(&p, "claude-code"), Some(expected));
        assert!(is_subagent_path(&p));
    }

    #[test]
    fn detect_parent_id_none_for_regular_and_lookalike_paths() {
        assert_eq!(
            detect_parent_id(
                Path::new("/Users/me/.claude/projects/x/ses.jsonl"),
                "claude-code"
            ),
            None
        );
        let lookalike = Path::new("/Users/me/.claude/projects/subagents-paper/ses.jsonl");
        assert_eq!(detect_parent_id(lookalike, "claude-code"), None);
        assert!(!is_subagent_path(lookalike));
        assert_eq!(
            detect_parent_id(Path::new("subagents/agent-1.jsonl"), "claude-code"),
            None
        );
    }

    /// Only the layout's own `subagents` dir names a parent: one an ancestor of
    /// the config dir is named makes neither a child nor a parent.
    #[test]
    fn detect_parent_id_ignores_an_ancestor_named_subagents() {
        let home = Path::new("/home/subagents/.claude/projects/p");
        let child = home.join("abc123/subagents/agent-a1.jsonl");
        let expected = AgentId::from_parts("claude-code", "abc123");
        assert_eq!(detect_parent_id(&child, "claude-code"), Some(expected));
        let root = home.join("abc123.jsonl");
        assert_eq!(detect_parent_id(&root, "claude-code"), None);
        assert!(!is_subagent_path(&root));
    }

    #[test]
    fn detect_parent_id_keys_on_parent_uuid_component() {
        let sub =
            Path::new("/Users/me/.claude/projects/-Users-me-proj/abc123/subagents/agent-1.jsonl");
        let expected = AgentId::from_parts("claude-code", "abc123");
        assert_eq!(detect_parent_id(sub, "claude-code"), Some(expected));
    }

    #[test]
    fn detect_parent_id_survives_cwd_split() {
        let under_a =
            Path::new("/Users/me/.claude/projects/-PROJECT-A/abc123/subagents/agent-1.jsonl");
        let under_b =
            Path::new("/Users/me/.claude/projects/-PROJECT-B/abc123/subagents/agent-1.jsonl");
        let expected = AgentId::from_parts("claude-code", "abc123");
        assert_eq!(detect_parent_id(under_a, "claude-code"), Some(expected));
        assert_eq!(detect_parent_id(under_b, "claude-code"), Some(expected));
        assert_eq!(
            detect_parent_id(under_a, "claude-code"),
            detect_parent_id(under_b, "claude-code"),
            "same <parent-uuid> under different project dirs resolves to the same parent"
        );
    }

    #[test]
    fn detect_parent_id_handles_workflow_nesting() {
        let sub = Path::new(
            "/Users/me/.claude/projects/p/abc123/subagents/workflows/wf_0d/agent-y.jsonl",
        );
        let expected = AgentId::from_parts("claude-code", "abc123");
        assert_eq!(detect_parent_id(sub, "claude-code"), Some(expected));
    }

    #[cfg(windows)]
    #[test]
    fn detect_parent_id_handles_backslash_paths() {
        let p = Path::new(r"C:\Users\Me\.claude\projects\x\abc123\subagents\agent-1.jsonl");
        let expected = AgentId::from_parts("claude-code", "abc123");
        assert_eq!(detect_parent_id(p, "claude-code"), Some(expected));
        assert!(is_subagent_path(p));
    }

    /// Every wire string a `DecodeError` carries is [`display_safe`]d, so a
    /// raw-stderr log of one can't carry a terminal escape.
    #[test]
    fn a_decode_error_carries_no_wire_escape() {
        let hostile = "x\u{1b}]0;pwned\u{7}\u{202e}y";
        for e in [
            DecodeError::not_an_object(hostile),
            DecodeError::missing(hostile, None, "cwd"),
            DecodeError::missing(hostile, Some(hostile), "cwd"),
            DecodeError::unsupported(hostile, hostile),
            DecodeError::invalid(hostile, "port", hostile),
        ] {
            let shown = e.to_string();
            assert!(
                !shown.chars().any(|c| c.is_control() || c == '\u{202e}'),
                "{shown:?}"
            );
        }
        assert_eq!(
            DecodeError::missing("codex", None, "cwd").to_string(),
            "codex payload has no cwd"
        );
    }

    #[test]
    fn rfc3339_parses_utc_shapes_and_rejects_garbage() {
        assert_eq!(
            rfc3339_to_epoch_secs("2026-07-16T12:00:05Z"),
            Some(1_784_203_205)
        );
        assert_eq!(
            rfc3339_to_epoch_secs("2026-07-16T12:00:05.123456+00:00"),
            Some(1_784_203_205)
        );
        assert_eq!(
            rfc3339_to_epoch_secs("2026-07-16T14:00:05+02:00"),
            Some(1_784_203_205)
        );
        assert_eq!(rfc3339_to_epoch_secs("1970-01-01T00:00:00Z"), Some(0));
        for bad in ["", "2026-07-16", "not a date", "2026-13-01T00:00:00Z"] {
            assert_eq!(rfc3339_to_epoch_secs(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn rfc3339_to_epoch_keeps_the_fraction_the_seconds_drop() {
        use std::time::Duration;
        assert_eq!(
            rfc3339_to_epoch("2026-07-16T12:00:05.123456+00:00"),
            Some(Duration::new(1_784_203_205, 123_456_000))
        );
        assert_eq!(
            rfc3339_to_epoch("2026-07-16T12:00:05.1234567891Z"),
            Some(Duration::new(1_784_203_205, 123_456_789)),
            "a digit past the nanosecond is cut"
        );
        assert_eq!(
            rfc3339_to_epoch("2026-07-16T12:00:05Z"),
            Some(Duration::from_secs(1_784_203_205))
        );
    }

    #[test]
    fn rfc3339_rejects_each_wrong_separator() {
        for bad in [
            "2026x07-16T12:00:05Z",
            "2026-07x16T12:00:05Z",
            "2026-07-16x12:00:05Z",
        ] {
            assert_eq!(rfc3339_to_epoch_secs(bad), None, "{bad:?}");
        }
        // A lower-case `t` is accepted too, and grok's
        // `normalize_path_key`'d stamps arrive lowercased.
        assert_eq!(
            rfc3339_to_epoch_secs("2026-07-16t12:00:05Z"),
            Some(1_784_203_205)
        );
        assert_eq!(
            rfc3339_to_epoch_secs("2026-07-16 12:00:05Z"),
            Some(1_784_203_205),
            "RFC 3339 §5.6's NOTE lets a space stand for the `T`"
        );
    }

    #[test]
    fn rfc3339_refuses_the_wider_grammar_its_parser_reads() {
        for bad in [
            "2026-07-16T12:00Z",
            "2026-07-16T12:00:05,5Z",
            "2026-07-16T12:00:05Z[UTC]",
            "20260716T120005Z",
            "+002026-07-16T12:00:05Z",
        ] {
            assert_eq!(rfc3339_to_epoch_secs(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn rfc3339_field_ranges_admit_the_last_valid_value_and_stop_at_the_next() {
        for (ok, bad) in [
            ("2026-07-31T12:00:05Z", "2026-07-32T12:00:05Z"),
            ("2026-07-16T23:00:05Z", "2026-07-16T24:00:05Z"),
            ("2026-07-16T12:59:05Z", "2026-07-16T12:60:05Z"),
            // 60 is the LEAP second, still in range; 61 never is.
            ("2026-07-16T12:00:60Z", "2026-07-16T12:00:61Z"),
            ("2026-07-16T12:00:05+23:00", "2026-07-16T12:00:05+24:00"),
            ("2026-07-16T12:00:05-00:59", "2026-07-16T12:00:05-00:60"),
        ] {
            assert!(rfc3339_to_epoch_secs(ok).is_some(), "{ok:?} must parse");
            assert_eq!(rfc3339_to_epoch_secs(bad), None, "{bad:?} must not");
        }
        assert_eq!(
            rfc3339_to_epoch_secs("2026-07-16T12:00:60Z"),
            rfc3339_to_epoch_secs("2026-07-16T12:00:59Z"),
            "the leap second lands on :59"
        );
        for bad in [
            "2026-07-00T12:00:05Z",
            "2026-02-31T12:00:05Z",
            "2026-07-16T12:00:05.Z",
            "2026-07-16T-1:00:05Z",
            "2026-07-16T+1:00:05Z",
            "2026-07-16T12:00:05+-1:00",
        ] {
            assert_eq!(rfc3339_to_epoch_secs(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn rfc3339_offset_grammar_is_exact_and_the_sign_moves_the_instant() {
        for bad in [
            "2026-07-16T12:00:05Zjunk",
            "2026-07-16T12:00:05+02-00",
            "2026-07-16T12:00:05+02:00extra",
            "2026-07-16T12:00:05+0200",
            "2026-07-16T12:00:05+02:00:30",
            "2026-07-16T12:00:05\u{2212}02:00",
        ] {
            assert_eq!(rfc3339_to_epoch_secs(bad), None, "{bad:?}");
        }
        // Same instant three ways: the sign inverts, and the offset MINUTES
        // carry weight (the `+05:30` class real wire stamps actually use).
        let utc = rfc3339_to_epoch_secs("2026-07-16T12:00:05Z").unwrap();
        assert_eq!(
            rfc3339_to_epoch_secs("2026-07-16T09:00:05-03:00"),
            Some(utc)
        );
        assert_eq!(
            rfc3339_to_epoch_secs("2026-07-16T17:30:05+05:30"),
            Some(utc)
        );
    }

    /// CC's tool hooks carry the level, which its transcript's assistant
    /// lines own (`claude_code::turn_effort`), and so no hook decodes it.
    #[test]
    fn a_tool_hooks_effort_level_decodes_nothing() {
        for event in ["PreToolUse", "PostToolUse", "PostToolUseFailure"] {
            let v = serde_json::json!({
                "_pixtuoid_source": "claude-code",
                "hook_event_name": event,
                "session_id": "ses-e",
                "transcript_path": "/p/ses-e.jsonl",
                "cwd": "/repo",
                "tool_name": "Bash",
                "tool_use_id": "t1",
                "effort": {"level": "xhigh"}
            });
            let evs = decode_hook_payload(v).unwrap();
            assert!(
                !evs.iter()
                    .any(|e| matches!(e, AgentEvent::ModelInfo { .. })),
                "{event} got {evs:?}"
            );
        }
    }

    /// CC's and codex's transcripts carry the model, so a hook's is a hint
    /// beside one; kimi's hook is the only one. `PostModelSwitch` names the
    /// model in `to_model`, beside a `requested_model` that may be an alias
    /// (<https://code.claude.com/docs/en/hooks#premodelswitch-input>).
    #[test]
    fn a_hook_s_model_is_a_hint_beside_a_transcript() {
        let long = "m".repeat(MAX_DECODED_FIELD_CHARS + 1);
        let capped = ellipsize(&long, MAX_DECODED_FIELD_CHARS);
        for (event, key) in [
            ("SessionStart", "model"),
            ("PostModelSwitch", "to_model"),
            ("UserPromptSubmit", "model"),
        ] {
            for (source, hint) in [("claude-code", true), ("codex", true), ("kimi", false)] {
                let models = |model: Option<&str>| {
                    let mut v = serde_json::json!({
                        "_pixtuoid_source": source,
                        "hook_event_name": event,
                        "session_id": "ses-m",
                        "cwd": "/repo",
                        "requested_model": "opus"
                    });
                    if let Some(model) = model {
                        v[key] = model.into();
                    }
                    let evs = decode_hook_payload(v).unwrap();
                    let models = evs.iter().filter_map(|e| match e {
                        AgentEvent::ModelHint { model, .. } => Some((true, model.clone())),
                        AgentEvent::ModelInfo { model, .. } => Some((false, model.clone()?)),
                        _ => None,
                    });
                    models.collect::<Vec<_>>()
                };
                let row = format!("{source} {event}");
                assert_eq!(models(Some(&long)), [(hint, capped.clone())], "{row}");
                assert_eq!(models(Some("")), [], "{row}");
                assert_eq!(models(None), [], "{row}");
            }
        }
    }
    use serde_json::json;

    /// The dispatch name is only a FALLBACK: `subagent_type` presence detects the
    /// dispatch on its own, so a tool outside the name still becomes a Task when
    /// it carries the field.
    #[test]
    fn the_dispatch_name_is_a_fallback_to_subagent_type_presence() {
        assert!(matches!(
            make_tool_detail("claude-code", DISPATCH_TOOL, None),
            ToolDetail::Task
        ));
        assert!(!matches!(
            make_tool_detail("claude-code", "Bash", None),
            ToolDetail::Task
        ));
        assert!(matches!(
            make_tool_detail(
                "claude-code",
                "Renamed",
                Some(&json!({"subagent_type": null}))
            ),
            ToolDetail::Task
        ));
    }

    #[test]
    fn task_prefixed_tools_without_subagent_type_are_not_the_dispatch() {
        for name in [
            "TaskCreate",
            "TaskUpdate",
            "TaskList",
            "TaskStop",
            "TaskOutput",
        ] {
            assert!(
                !make_tool_detail("test", name, Some(&json!({"id": "t-1"}))).is_task(),
                "{name} (no subagent_type) must be a Generic tool, not the subagent dispatch"
            );
        }
        assert!(!make_tool_detail("test", "Task", None).is_task());
        assert!(make_tool_detail("test", "Agent", None).is_task());
        assert!(
            make_tool_detail("test", "Task", Some(&json!({"subagent_type": "x"}))).is_task(),
            "a legacy-named dispatch is still caught by the subagent_type field"
        );
        assert!(
            make_tool_detail(
                "test",
                "WhateverUpstreamRenamesItTo",
                Some(&json!({"subagent_type": "x"}))
            )
            .is_task(),
            "a renamed dispatch is still caught by the subagent_type field"
        );
    }

    fn decode_single(v: Value) -> AgentEvent {
        let mut evs = decode_hook_payload(v).expect("decodes");
        assert_eq!(evs.len(), 1, "expected exactly one event, got {evs:?}");
        evs.pop().expect("one event")
    }

    #[test]
    fn a_permission_request_names_its_tool_and_kimis_its_call() {
        for (source, extra, call) in [
            ("claude-code", json!({}), None),
            ("kimi", json!({"tool_call_id": "call_k"}), Some("call_k")),
            ("kimi", json!({"tool_call_id": ""}), None),
        ] {
            let mut v = json!({
                "hook_event_name": "PermissionRequest", "session_id": "s",
                "tool_name": "Bash", "tool_input": {"command": "ls"},
                "_pixtuoid_source": source,
            });
            v.as_object_mut()
                .expect("an object")
                .extend(extra.as_object().expect("an object").clone());
            let evs = decode_hook_payload(v).expect("decodes");
            assert!(
                matches!(&evs[..], [AgentEvent::Identity { .. }, AgentEvent::UserActionRequest {
                    tool_use_id, tool_name: Some(n), turn: None, .. }]
                    if tool_use_id.as_deref() == call && n == "Bash"),
                "{source}: {evs:?}"
            );
        }
    }

    #[test]
    fn codex_permission_request_maps_to_identity_plus_user_action_request() {
        // The captured Codex shape carries no cwd.
        let evs = decode_hook_payload(json!({
            "hook_event_name": "PermissionRequest",
            "session_id": "s",
            "_pixtuoid_source": "codex"
        }))
        .expect("decodes");
        assert_eq!(evs.len(), 2, "Identity + UserActionRequest, got {evs:?}");
        match &evs[0] {
            AgentEvent::Identity {
                source,
                session_id,
                cwd,
                ..
            } => {
                assert_eq!(source, "codex");
                assert_eq!(session_id, "s");
                assert_eq!(*cwd, None, "no cwd on the wire → None");
            }
            other => panic!("expected leading Identity, got {other:?}"),
        }
        assert!(matches!(evs[1], AgentEvent::UserActionRequest { .. }));
    }

    /// A failed or denied call's hook ends it as a successful one's does, under
    /// the call-id key each source spells.
    #[test]
    fn a_failed_or_denied_calls_hook_ends_it() {
        for (source, key, event) in [
            ("claude-code", "tool_use_id", "PostToolUseFailure"),
            ("claude-code", "tool_use_id", "PermissionDenied"),
            ("kimi", "tool_call_id", "PostToolUseFailure"),
        ] {
            let decode = |name: &str| {
                let mut v = json!({
                    "_pixtuoid_source": source, "hook_event_name": name,
                    "session_id": "s", "cwd": "/repo", "tool_name": "Bash",
                });
                v[key] = json!("t1");
                decode_hook_payload(v).expect("decodes")
            };
            let ended = decode(event);
            assert!(
                ended.iter().any(|e| matches!(e,
                    AgentEvent::ToolUseEnd { tool_use_id: Some(id), .. } if id == "t1")),
                "{source} {event}: {ended:?}"
            );
            assert_eq!(ended, decode("PostToolUse"), "{source} {event}");
        }
    }

    #[test]
    fn post_tool_use_without_cwd_decodes_to_identity_with_none_cwd() {
        // Real CC PostToolUse payloads can omit cwd.
        let evs = decode_hook_payload(json!({
            "_pixtuoid_source": "claude-code",
            "hook_event_name": "PostToolUse",
            "session_id": "ses-abc",
            "transcript_path": "/p/ses-abc.jsonl",
            "tool_name": "Bash",
            "tool_use_id": "t1"
        }))
        .expect("decodes");
        assert_eq!(evs.len(), 2, "Identity + ToolUseEnd, got {evs:?}");
        match &evs[0] {
            AgentEvent::Identity {
                source,
                session_id,
                cwd,
                ..
            } => {
                assert_eq!(source, crate::source::claude_code::SOURCE_NAME);
                assert_eq!(session_id, "ses-abc");
                assert_eq!(*cwd, None, "absent cwd must map to None");
            }
            other => panic!("expected leading Identity, got {other:?}"),
        }
        assert!(matches!(evs[1], AgentEvent::ToolUseEnd { .. }));
    }

    #[test]
    fn empty_cwd_on_tool_hook_decodes_to_identity_with_none_cwd() {
        let evs = decode_hook_payload(json!({
            "_pixtuoid_source": "claude-code",
            "hook_event_name": "Notification",
            "notification_type": "permission_prompt",
            "session_id": "ses-abc",
            "transcript_path": "/p/ses-abc.jsonl",
            "cwd": "",
            "message": "permission?"
        }))
        .expect("decodes");
        match &evs[0] {
            AgentEvent::Identity { cwd, .. } => {
                assert_eq!(*cwd, None, "empty cwd must map to None, not Some(\"\")");
            }
            other => panic!("expected leading Identity, got {other:?}"),
        }
    }

    #[test]
    fn cc_session_start_reason_source_does_not_hijack_cli_source() {
        let ev = decode_single(json!({
            "_pixtuoid_source": "claude-code",
            "hook_event_name": "SessionStart",
            "session_id": "ses-abc",
            "transcript_path": "/Users/me/.claude/projects/x/ses-abc.jsonl",
            "cwd": "/repo",
            "source": "startup"
        }));
        match ev {
            AgentEvent::SessionStart {
                agent_id, source, ..
            } => {
                assert_eq!(source, crate::source::claude_code::SOURCE_NAME);
                assert_eq!(
                    agent_id,
                    AgentId::from_parts(crate::source::claude_code::SOURCE_NAME, "ses-abc"),
                    "must coalesce with tool/JSONL/SessionEnd events on the claude-code id"
                );
            }
            other => panic!("expected SessionStart, got {other:?}"),
        }
    }

    /// A blank stamp names no CLI, as an absent one: a writer past the shim
    /// that stamps `""` mints no slot whose source the gate cannot resolve.
    #[test]
    fn an_unstamped_hook_payload_decodes_to_nothing() {
        let v = json!({
            "hook_event_name": "SessionStart",
            "session_id": "ses-abc",
            "cwd": "/repo",
        });
        for stamp in [None, Some("")] {
            let evs = match stamp {
                Some(stamp) => test_decode(stamp, &v),
                None => decode_hook_payload(v.clone()),
            }
            .expect("no decode error");
            assert!(evs.is_empty(), "{stamp:?}: {evs:?}");
        }
    }

    #[test]
    fn subagent_hooks_from_sources_without_a_custom_decoder_bail() {
        for event in ["SubagentStart", "SubagentStop"] {
            let ev = decode_hook_payload(json!({
                "hook_event_name": event,
                "session_id": "s",
                "agent_id": "child",
                "cwd": "/repo",
                "_pixtuoid_source": "some-future-cli"
            }));
            assert!(ev.is_err(), "an unregistered source's {event} must bail");
        }
    }

    #[test]
    fn unknown_reasonix_event_errs_end_to_end_not_falls_through() {
        let ev = decode_hook_payload(json!({
            "_pixtuoid_source": "reasonix",
            "event": "PreCompact",
            "cwd": "/repo",
            "sessionId": "s"
        }));
        let msg = ev.expect_err("unknown rx event must bail").to_string();
        assert!(
            msg.contains("reasonix") && msg.contains("PreCompact") && !msg.contains("sessionId"),
            "error must be the rx decoder's unknown-event bail, got: {msg}"
        );
    }

    #[test]
    fn unknown_source_decodes_cc_shaped_under_its_own_namespace() {
        let ev = decode_single(json!({
            "hook_event_name": "Stop",
            "session_id": "s-1",
            "_pixtuoid_source": "some-future-cli"
        }));
        assert_eq!(
            ev.agent_id(),
            AgentId::from_parts("some-future-cli", "s-1"),
            "unknown source keys under its own namespace, not claude-code's"
        );
    }

    #[test]
    fn ellipsize_caps_on_chars_only_past_the_limit() {
        // Multi-byte chars, so a byte-slicing regression panics or garbles.
        let at = "é".repeat(MAX_DECODED_FIELD_CHARS);
        assert_eq!(ellipsize(&at, MAX_DECODED_FIELD_CHARS), at);
        let over = "é".repeat(MAX_DECODED_FIELD_CHARS + 1);
        let capped = ellipsize(&over, MAX_DECODED_FIELD_CHARS);
        assert_eq!(capped.chars().count(), MAX_DECODED_FIELD_CHARS + 1);
        assert!(capped.ends_with('…'), "cap must be marked: {capped:?}");
    }

    #[test]
    fn cwd_basename_label_caps_a_content_derived_basename() {
        let long = "é".repeat(MAX_DECODED_FIELD_CHARS * 10);
        let label = cwd_basename_label("cc", Path::new(&long)).expect("a basename exists");
        assert_eq!(
            label.chars().count(),
            "cc·".chars().count() + MAX_DECODED_FIELD_CHARS + 1
        );
        assert!(label.ends_with('…'));
        assert_eq!(
            cwd_basename_label("cc", Path::new("/repo/app")),
            Some("cc·app".to_string())
        );
    }

    #[test]
    fn cwd_basename_label_is_none_for_empty_and_root() {
        assert_eq!(cwd_basename_label("cc", Path::new("")), None);
        assert_eq!(cwd_basename_label("cc", Path::new("/")), None);
    }

    #[test]
    fn a_folder_names_its_agent_and_none_leaves_the_bare_prefix() {
        for (cwd, want) in [
            ("/Users/me/dotfiles", "cx·dotfiles"),
            ("/", "cx"),
            ("", "cx"),
        ] {
            let got = crate::state::SlotLabel::from_cwd_or_prefix("codex", Path::new(cwd));
            assert_eq!(&*got, want, "{cwd:?}");
        }
    }

    /// Kimi names Claude Code's tools and gives their file under `path`
    /// (<https://raw.githubusercontent.com/MoonshotAI/kimi-code/%40moonshot-ai/kimi-code%402.12.0/docs/en/reference/tools.md>).
    #[test]
    fn a_shared_hook_call_shows_its_target() {
        for (source, tool, input, shown) in [
            (
                "claude-code",
                "Edit",
                json!({"file_path": "/r/a.rs"}),
                "Edit: a.rs",
            ),
            ("kimi", "Read", json!({"path": "/r/a.rs"}), "Read: a.rs"),
            (
                "claude-code",
                "Bash",
                json!({"command": "ls /r"}),
                "Bash: ls /r",
            ),
            (
                "claude-code",
                "PowerShell",
                json!({"command": "ls"}),
                "PowerShell: ls",
            ),
            (
                "claude-code",
                "Grep",
                json!({"pattern": "fn ", "path": "/r/src"}),
                "Grep: fn ",
            ),
            (
                "claude-code",
                "WebFetch",
                json!({"url": "https://a/b"}),
                "WebFetch: https://a/b",
            ),
            (
                "claude-code",
                "WebSearch",
                json!({"query": "pixel art"}),
                "WebSearch: pixel art",
            ),
        ] {
            assert_eq!(
                make_tool_detail(source, tool, Some(&input)).display(),
                shown,
                "{source}"
            );
        }
    }

    /// A target too long to show loses its end, so a path in full would lose
    /// the one part that tells it from its neighbours.
    #[test]
    fn a_path_shows_its_last_part_and_a_text_its_start() {
        for (args, shown) in [
            (
                json!({"path": "/Users/a/shop/src/Button.tsx"}),
                "t: Button.tsx",
            ),
            (json!({"path": "src/lib.rs"}), "t: lib.rs"),
            (json!({"path": "/Users/a/shop/"}), "t: shop"),
            (json!({"path": "."}), "t: ."),
            (json!({"path": "/"}), "t: /"),
            (json!({"command": "cat src/lib.rs"}), "t: cat src/lib.rs"),
        ] {
            assert_eq!(
                generic_keyed_detail("copilot", "t", Some(&args)).display(),
                shown
            );
        }
    }

    use crate::test_capture::capture_logs;

    #[test]
    fn unknown_dispatch_breadcrumb_fires_only_for_a_renamed_dispatch() {
        let renamed = capture_logs(|| {
            let d = make_tool_detail(
                "claude-code",
                "DelegateZ",
                Some(&json!({"subagent_type": "explorer"})),
            );
            assert!(d.is_task());
        });
        assert!(
            crate::source::drift::breadcrumbed(
                &renamed,
                "claude-code",
                crate::source::drift::DriftKind::UnknownDispatch,
                &[("tool", "DelegateZ")]
            ),
            "a dispatch under an unrecognised name must leave the drift breadcrumb, got:\n{renamed}"
        );
        let known = capture_logs(|| {
            let d = make_tool_detail(
                "claude-code",
                "Agent",
                Some(&json!({"subagent_type": "explorer"})),
            );
            assert!(d.is_task());
        });
        assert!(
            !known.contains(crate::source::drift::TARGET),
            "the known dispatch name must stay breadcrumb-silent, got:\n{known}"
        );
    }

    #[test]
    fn the_grok_cross_fire_drop_leaves_no_breadcrumb() {
        let cross_fire = capture_logs(|| {
            assert!(
                decode_hook_payload(json!({
                    "hookEventName": "pre_tool_use",
                    "sessionId": "ses-1",
                    "_pixtuoid_source": "claude-code",
                }))
                .is_ok()
            );
        });
        assert!(
            !cross_fire.contains(crate::source::drift::TARGET),
            "the grok cross-fire drop must stay breadcrumb-silent, got:\n{cross_fire}"
        );
    }

    #[test]
    fn a_permission_request_naming_no_tool_leaves_a_drift_breadcrumb() {
        use crate::source::drift::{DriftKind, TARGET, breadcrumbed};
        for (source, extra) in [
            ("claude-code", json!({})),
            ("codex", json!({"turn_id": "t"})),
        ] {
            for name in [None, Some("Bash")] {
                let mut v = json!({
                    "hook_event_name": "PermissionRequest", "session_id": "s",
                    "_pixtuoid_source": source,
                });
                let obj = v.as_object_mut().expect("an object");
                obj.extend(extra.as_object().expect("an object").clone());
                if let Some(n) = name {
                    obj.insert("tool_name".into(), json!(n));
                }
                let logs = capture_logs(|| {
                    decode_hook_payload(v).expect("decodes");
                });
                if name.is_some() {
                    assert!(!logs.contains(TARGET), "{source}: {logs}");
                    continue;
                }
                let fields = [("event", "PermissionRequest"), ("field", "tool_name")];
                assert!(
                    breadcrumbed(&logs, source, DriftKind::MissingField, &fields),
                    "{fields:?} in\n{logs}"
                );
            }
        }
    }

    /// By the whole name, since a part misleads, and by its own CLI's names
    /// alone, so one that renames a tool leaves no other CLI's word for it.
    #[test]
    fn a_tool_s_kind_is_its_own_clis_to_say() {
        for (source, tool, kind) in [
            ("claude-code", "PowerShell", ToolKind::Shell),
            ("claude-code", "REPL", ToolKind::Shell),
            ("claude-code", "search_replace", ToolKind::Other),
            ("grok", "search_replace", ToolKind::Edit),
            ("grok", "write", ToolKind::Edit),
            ("omp", "ast_edit", ToolKind::Edit),
            ("omp", "find", ToolKind::Search),
            ("reasonix", "delete_range", ToolKind::Edit),
            ("codex", "exec", ToolKind::Shell),
            ("codex", "write_stdin", ToolKind::Shell),
            ("codex", "view_image", ToolKind::Other),
            ("codewhale", "Run", ToolKind::Shell),
            ("codewhale", "execute_tools", ToolKind::Shell),
            ("dsh", "run_code", ToolKind::Shell),
            ("hermes", "execute_code", ToolKind::Shell),
            ("omp", "eval", ToolKind::Shell),
            ("opencode", "execute", ToolKind::Shell),
            ("copilot", "write_bash", ToolKind::Shell),
            ("copilot", "write_agent", ToolKind::Other),
            ("copilot", "read_agent", ToolKind::Other),
            ("no-such-cli", "Read", ToolKind::Other),
        ] {
            let detail = generic_tool_detail(source, tool, None);
            assert_eq!(detail.kind(), kind, "{source}: {tool}");
        }
    }

    #[test]
    fn a_tool_s_name_and_target_are_each_capped() {
        let long = "T".repeat(MAX_DECODED_FIELD_CHARS * 10);
        let detail = generic_keyed_detail("copilot", &long, Some(&json!({ "path": long })));
        for (part, cap) in [
            (Some(detail.tool()), MAX_DECODED_FIELD_CHARS),
            (detail.target(), MAX_TOOL_TARGET_CHARS),
        ] {
            let part = part.expect("both parts are given");
            assert_eq!(part.chars().count(), cap + 1);
            assert!(part.ends_with(ELLIPSIS));
        }
    }

    #[test]
    fn a_tool_whose_line_gives_no_name_or_a_blank_one_reads_as_a_question_mark() {
        for name in ["", " "] {
            assert_eq!(
                generic_tool_detail("copilot", name, None).tool(),
                "?",
                "{name:?}"
            );
        }
    }

    #[test]
    fn a_blank_or_unlisted_argument_is_no_target() {
        for (args, target) in [
            (json!({"other": "x"}), None),
            // A model may leave an optional key blank: the scan reads past it.
            (json!({"command": " ", "path": "src"}), Some("src")),
        ] {
            let detail = generic_keyed_detail("copilot", "t", Some(&args));
            assert_eq!(detail.target(), target, "{args}");
        }
        // A target found without the scan (codex's) is blank-checked too.
        assert_eq!(
            generic_tool_detail("copilot", "view", Some("  ")).target(),
            None
        );
    }

    #[test]
    fn every_agent_decoder_caps_its_tool_display() {
        use crate::source::{
            antigravity, claude_code, codewhale, codex, copilot, dsh, grok, hermes, jcode, kimi,
            omp, opencode, reasonix, registry,
        };
        use serde_json::json;
        use std::collections::HashSet;

        let name_s = "N".repeat(MAX_DECODED_FIELD_CHARS * 2);
        let tgt_s = "T".repeat(MAX_TOOL_TARGET_CHARS * 5);
        // codewhale's `tool_args` is a JSON STRING, not an object
        // (`codewhale/fixtures/tool-run-hermetic`) — embed the
        // over-cap target inside it so its target chokepoint is exercised too.
        let cw_args_s = format!("{{\"command\":\"{tgt_s}\"}}");
        // Borrow as &str (Copy) so each row's closure captures by copy — a String
        // would be MOVED into its first json! and break the `Fn` table.
        let (name, tgt, cw_args) = (name_s.as_str(), tgt_s.as_str(), cw_args_s.as_str());
        // Widest a capped display can be: capped name + ": " + capped target,
        // each gaining one '…'.
        let bound = MAX_DECODED_FIELD_CHARS + 1 + ": ".len() + MAX_TOOL_TARGET_CHARS + 1;

        type Row<'a> = (&'static str, Box<dyn Fn() -> Vec<AgentEvent> + 'a>);
        let table: Vec<Row> = vec![
            (
                claude_code::SOURCE_NAME,
                Box::new(|| {
                    claude_code::decode_cc_line(
                        "/p/ses-a.jsonl",
                        "claude-code",
                        json!({"type":"assistant","message":{"content":[
                            {"type":"tool_use","id":"t1","name":name,"input":{"file_path":tgt}}]}}),
                    )
                }),
            ),
            (
                codex::SOURCE_NAME,
                Box::new(|| {
                    codex::decode_codex_line(
                        "/p/rollout.jsonl",
                        "codex",
                        json!({"type":"response_item","payload":{"type":"function_call","name":name}}),
                    )
                }),
            ),
            (
                antigravity::SOURCE_NAME,
                Box::new(|| {
                    antigravity::decode_ag_line(
                        "/x/transcript.jsonl",
                        "antigravity",
                        json!({"type":"PLANNER_RESPONSE","step_index":0,"tool_calls":[
                            {"name":name,"args":{"CommandLine":tgt}}]}),
                    )
                }),
            ),
            (
                copilot::SOURCE_NAME,
                Box::new(|| {
                    copilot::decode_copilot_line(
                        "/c/id/events.jsonl",
                        "copilot",
                        json!({"type":"tool.execution_start","data":{
                            "toolCallId":"tc1","toolName":name,"arguments":{"command":tgt}}}),
                    )
                }),
            ),
            (
                omp::SOURCE_NAME,
                Box::new(|| {
                    omp::decode_omp_line(
                        "/o/s.jsonl",
                        "omp",
                        json!({"type":"message","message":{"role":"assistant","content":[
                            {"type":"toolCall","id":"t1","name":name,"arguments":{"command":tgt}}]}}),
                    )
                }),
            ),
            (
                jcode::SOURCE_NAME,
                Box::new(|| {
                    test_decode(
                        jcode::SOURCE_NAME,
                        &json!({
                        "event":"pre_tool","session_id":"session_fox_123_a","tool_name":name}),
                    )
                    .expect("jcode decodes")
                }),
            ),
            (
                reasonix::SOURCE_NAME,
                Box::new(|| {
                    test_decode(reasonix::SOURCE_NAME, &json!({
                        "event":"PreToolUse","sessionId":"s","cwd":"/r","toolName":name,"toolArgs":{"command":tgt}}))
                    .expect("reasonix decodes")
                }),
            ),
            (
                dsh::SOURCE_NAME,
                Box::new(|| {
                    test_decode(
                        dsh::SOURCE_NAME,
                        &json!({
                        "type":"tool_call","sessionId":"s1","callId":"c1","toolName":name}),
                    )
                    .expect("dsh decodes")
                }),
            ),
            (
                codewhale::SOURCE_NAME,
                Box::new(|| {
                    test_decode(
                        codewhale::SOURCE_NAME,
                        &json!({
                        "event":"tool_call_before","session_id":"s","cwd":"/r","tool":name,
                        "tool_args":cw_args}),
                    )
                    .expect("codewhale decodes")
                }),
            ),
            (
                opencode::SOURCE_NAME,
                Box::new(|| {
                    test_decode(
                        opencode::SOURCE_NAME,
                        &json!({
                        "type":"session.tool.input.started",
                        "data":{"sessionID":"ses-1","id":"c1","name":name}}),
                    )
                    .expect("opencode decodes")
                }),
            ),
            (
                hermes::SOURCE_NAME,
                Box::new(|| {
                    test_decode(
                        hermes::SOURCE_NAME,
                        &json!({
                        "hook_event_name":"pre_tool_call","session_id":"s","cwd":"/r",
                        "tool_name":name,"args":{"command":tgt}}),
                    )
                    .expect("hermes decodes")
                }),
            ),
            (
                grok::SOURCE_NAME,
                Box::new(|| {
                    test_decode(
                        grok::SOURCE_NAME,
                        &json!({
                        "hookEventName":"pre_tool_use","sessionId":"s","cwd":"/r",
                        "workspaceRoot":"/r","toolName":name,"toolUseId":"c1",
                        "toolInput":{"command":tgt},"toolInputTruncated":false}),
                    )
                    .expect("grok decodes")
                }),
            ),
            (
                // kimi's `extend` hands PreToolUse to the shared arm, whose cap applies.
                kimi::SOURCE_NAME,
                Box::new(|| {
                    test_decode(
                        kimi::SOURCE_NAME,
                        &json!({
                        "hook_event_name":"PreToolUse","session_id":"s","cwd":"/r",
                        "tool_name":name,"tool_input":{"command":tgt},"tool_use_id":"c1"}),
                    )
                    .expect("kimi decodes")
                }),
            ),
        ];

        for (src, decode) in &table {
            let evs = decode();
            let display = evs
                .iter()
                .find_map(|e| match e {
                    AgentEvent::ToolUseStart {
                        detail: Some(d), ..
                    } => Some(d.display().to_string()),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("{src}: decoder emitted no ToolUseStart with a detail"));
            assert!(
                display.chars().count() <= bound,
                "{src}: tool display {} chars > cap bound {bound} — a chokepoint bypass leaks raw content",
                display.chars().count()
            );
            assert!(
                display.ends_with('…'),
                "{src}: display {display:?} did not end with the ellipsis — cap did not fire"
            );
        }

        let covered: HashSet<&str> = table.iter().map(|(n, _)| *n).collect();
        for s in crate::source::registry::registered_source_names() {
            let daemon = registry::descriptor_for(s).is_some_and(|d| d.is_daemon());
            if !daemon {
                assert!(covered.contains(s), "add {s} to the decoder cap table");
            }
        }
        for &c in &covered {
            let daemon = registry::descriptor_for(c).is_some_and(|d| d.is_daemon());
            assert!(!daemon, "{c} is a daemon — remove it from the cap table");
        }
    }

    /// How a source derives its [`AgentEvent::UserActionRequest`]`.reason` — the axis this gate keys on.
    enum ReasonKind {
        /// Minted from raw wire content: must route through `ellipsize`.
        Wire,
        /// A fixed `&'static str`: the over-cap wire value must NOT leak in, so
        /// a later switch to a wire field cannot slip past uncapped.
        Fixed,
        /// No [`AgentEvent::UserActionRequest`] reason on the wire today. The row exists so adding one forces a visit.
        NoReason,
    }

    #[test]
    fn every_agent_decoder_caps_its_user_action_request_reason() {
        use crate::source::{
            antigravity, claude_code, codewhale, codex, copilot, dsh, grok, hermes, jcode, kimi,
            omp, opencode, reasonix, registry,
        };
        use serde_json::json;
        use std::collections::HashSet;

        let raw_s = "R".repeat(MAX_DECODED_FIELD_CHARS * 4);
        let raw = raw_s.as_str();
        // A prefix long enough that a Fixed reason cannot contain it by accident.
        let marker = &raw_s[..MAX_DECODED_FIELD_CHARS / 2];
        let bound = MAX_DECODED_FIELD_CHARS + 1;

        type Row<'a> = (
            &'static str,
            ReasonKind,
            Box<dyn Fn() -> Vec<AgentEvent> + 'a>,
        );
        let table: Vec<Row> = vec![
            (
                claude_code::SOURCE_NAME,
                ReasonKind::Wire,
                Box::new(|| {
                    test_decode(
                        claude_code::SOURCE_NAME,
                        &json!({
                        "hook_event_name":"Notification","session_id":"s","cwd":"/r",
                        "notification_type":"permission_prompt","message":raw}),
                    )
                    .expect("cc decodes")
                }),
            ),
            (
                codex::SOURCE_NAME,
                ReasonKind::Fixed,
                Box::new(|| {
                    test_decode(
                        codex::SOURCE_NAME,
                        &json!({
                        "hook_event_name":"PermissionRequest","session_id":"s","cwd":"/r",
                        "message":raw}),
                    )
                    .expect("codex decodes")
                }),
            ),
            (
                antigravity::SOURCE_NAME,
                ReasonKind::Fixed,
                Box::new(|| {
                    antigravity::decode_ag_line(
                        "/x/transcript.jsonl",
                        "antigravity",
                        json!({"type":"PLANNER_RESPONSE","step_index":0,"tool_calls":[
                            {"name":"ask_permission","args":{"CommandLine":raw}}]}),
                    )
                }),
            ),
            (
                copilot::SOURCE_NAME,
                ReasonKind::Wire,
                Box::new(|| {
                    copilot::decode_copilot_line(
                        "/c/id/events.jsonl",
                        "copilot",
                        json!({"type":"permission.requested","data":{
                            "permissionRequest":{"kind":raw}}}),
                    )
                }),
            ),
            (
                omp::SOURCE_NAME,
                ReasonKind::Wire,
                Box::new(|| {
                    omp::decode_omp_line(
                        "/o/s.jsonl",
                        "omp",
                        json!({"type":"message","message":{"role":"assistant","content":[
                            {"type":"toolCall","id":"t1","name":"ask","arguments":{},"intent":raw}]}}),
                    )
                }),
            ),
            (
                reasonix::SOURCE_NAME,
                ReasonKind::Wire,
                Box::new(|| {
                    test_decode(
                        reasonix::SOURCE_NAME,
                        &json!({"event":"Notification","sessionId":"s","cwd":"/r","message":raw}),
                    )
                    .expect("reasonix decodes")
                }),
            ),
            (
                dsh::SOURCE_NAME,
                ReasonKind::Wire,
                Box::new(|| {
                    test_decode(
                        dsh::SOURCE_NAME,
                        &json!({
                        "type":"approval_asked","sessionId":"s1","toolName":"bash","reason":raw}),
                    )
                    .expect("dsh decodes")
                }),
            ),
            (
                opencode::SOURCE_NAME,
                ReasonKind::Wire,
                Box::new(|| {
                    test_decode(
                        opencode::SOURCE_NAME,
                        &json!({
                        "type":"permission.asked",
                        "data":{"sessionID":"ses-1","action":raw}}),
                    )
                    .expect("opencode decodes")
                }),
            ),
            (
                grok::SOURCE_NAME,
                ReasonKind::Wire,
                Box::new(|| {
                    test_decode(
                        grok::SOURCE_NAME,
                        &json!({
                        "hookEventName":"notification","sessionId":"s","cwd":"/r",
                        "workspaceRoot":"/r","notificationType":"permission_prompt",
                        "message":raw}),
                    )
                    .expect("grok decodes")
                }),
            ),
            (
                codewhale::SOURCE_NAME,
                ReasonKind::NoReason,
                Box::new(|| {
                    test_decode(
                        codewhale::SOURCE_NAME,
                        &json!({
                        "event":"waiting_for_user","session_id":"s","cwd":"/r","message":raw}),
                    )
                    .expect("codewhale decodes")
                }),
            ),
            (
                jcode::SOURCE_NAME,
                ReasonKind::NoReason,
                Box::new(|| {
                    test_decode(
                        jcode::SOURCE_NAME,
                        &json!({
                        "event":"pre_tool","session_id":"session_fox_123_a",
                        "tool_name":"bash","message":raw}),
                    )
                    .expect("jcode decodes")
                }),
            ),
            (
                // hermes may add kinds
                // (<https://github.com/NousResearch/hermes-agent/blob/v1.1.2/apps/docs/content/en/user-guide/features/hooks.md?plain=1#L1670>),
                // so the reason must route through `ellipsize` too.
                hermes::SOURCE_NAME,
                ReasonKind::Wire,
                Box::new(|| {
                    test_decode(
                        hermes::SOURCE_NAME,
                        &json!({
                        "hook_event_name":"on_human_input_request","session_id":"s","cwd":"/r",
                        "request_id":"r1","kind":raw}),
                    )
                    .expect("hermes decodes")
                }),
            ),
            (
                kimi::SOURCE_NAME,
                ReasonKind::Fixed,
                Box::new(|| {
                    test_decode(
                        kimi::SOURCE_NAME,
                        &json!({
                        "hook_event_name":"PermissionRequest","session_id":"s","cwd":"/r",
                        "message":raw}),
                    )
                    .expect("kimi decodes")
                }),
            ),
        ];

        for (src, kind, decode) in &table {
            let evs = decode();
            let reason = evs.iter().find_map(|e| match e {
                AgentEvent::UserActionRequest { reason, .. } => reason.clone(),
                _ => None,
            });
            match kind {
                ReasonKind::Wire => {
                    let reason = reason.unwrap_or_else(|| {
                        panic!("{src}: expected a reason, got {evs:?}");
                    });
                    assert!(
                        reason.chars().count() <= bound,
                        "{src}: UserActionRequest reason {} chars > cap bound {bound} — a \
                         chokepoint bypass leaks raw content into slot state",
                        reason.chars().count()
                    );
                    assert!(
                        reason.ends_with('…'),
                        "{src}: reason {reason:?} did not end with the ellipsis — cap did not fire"
                    );
                }
                ReasonKind::Fixed => {
                    let reason = reason.unwrap_or_else(|| {
                        panic!("{src}: expected a reason, got {evs:?}");
                    });
                    assert!(
                        !reason.contains(marker) && reason.chars().count() <= bound,
                        "{src}: reason {reason:?} is no longer a fixed string — route \
                         the wire value through `ellipsize` and move this row to Wire"
                    );
                }
                ReasonKind::NoReason => assert!(
                    reason.is_none(),
                    "{src}: grew a reason ({reason:?}) — classify it in this table"
                ),
            }
        }

        let covered: HashSet<&str> = table.iter().map(|(n, _, _)| *n).collect();
        for s in registry::registered_source_names() {
            let daemon = registry::descriptor_for(s).is_some_and(|d| d.is_daemon());
            if !daemon {
                assert!(
                    covered.contains(s),
                    "add {s} to the UserActionRequest-reason cap table"
                );
            }
        }
        for &c in &covered {
            let daemon = registry::descriptor_for(c).is_some_and(|d| d.is_daemon());
            assert!(!daemon, "{c} is a daemon — remove it from the cap table");
        }
    }

    #[test]
    fn daemon_source_payload_decodes_to_zero_agent_events() {
        let v = json!({"_pixtuoid_source": "openclaw", "type": "gateway_start", "_pid": 1});
        let evs = decode_hook_payload(v).expect("a daemon payload must not error");
        assert!(
            evs.is_empty(),
            "a daemon source decodes to zero AgentEvents (presence rides the sibling channel), got {evs:?}"
        );
    }

    fn grok_payload(tag: &str) -> Value {
        json!({
            "_pixtuoid_source": tag,
            "hookEventName": "pre_tool_use",
            "sessionId": "0197fa30-sess",
            "cwd": "/repo",
            "workspaceRoot": "/repo",
            "timestamp": "2026-07-16T12:00:00Z",
            "toolName": "run_terminal_command",
            "toolUseId": "call_1",
            "toolInput": {"command": "ls"},
            "toolInputTruncated": false
        })
    }

    #[test]
    fn cross_fired_grok_payloads_are_dropped_quietly() {
        let evs = decode_hook_payload(grok_payload("claude-code"))
            .unwrap_or_else(|e| panic!("a cross-fired payload must be Ok, got {e}"));
        assert!(
            evs.is_empty(),
            "a cross-fired grok payload must decode to zero events, got {evs:?}"
        );
        assert!(
            decode_hook_payload(grok_payload("some-future-cli")).is_err(),
            "a non-cc camelCase payload must bail (observed), not drop silently"
        );
    }

    #[test]
    fn cc_payloads_still_decode_normally_despite_the_guard() {
        let evs = decode_hook_payload(json!({
            "_pixtuoid_source": "claude-code",
            "hook_event_name": "PreToolUse",
            "session_id": "cc-sess",
            "cwd": "/repo",
            "tool_name": "Bash",
            "tool_use_id": "toolu_1",
            "tool_input": {"command": "ls"}
        }))
        .expect("decodes");
        assert!(!evs.is_empty());
    }

    use crate::source::drift::breadcrumbed;
    /// `v` stamped as `source`'s, decoded, with what it logged.
    fn stamped_decode(source: &str, v: &Value) -> (DecodeResult<Vec<AgentEvent>>, String) {
        let mut out = None;
        let logs = crate::test_capture::capture_logs(|| out = Some(test_decode(source, v)));
        (out.expect("ran"), logs)
    }

    /// The hook-decoding rows, which each `every_hook_source_*` test covers exactly.
    fn hook_sources() -> std::collections::BTreeSet<&'static str> {
        crate::source::registry::REGISTRY
            .iter()
            .filter(|d| d.hook().is_some())
            .map(|d| d.name)
            .collect()
    }

    /// A session key an arm keys on breadcrumbs its absence, for `pixtuoid
    /// doctor` to count, however the source spells it.
    #[test]
    fn every_hook_source_breadcrumbs_a_missing_session_key() {
        use crate::source::drift::DriftKind;
        use crate::source::{
            antigravity, claude_code, codewhale, codex, dsh, grok, hermes, jcode, kimi, omp,
            opencode, reasonix,
        };
        let rows = [
            (
                claude_code::SOURCE_NAME,
                json!({"hook_event_name": "PreToolUse"}),
                "session_id",
            ),
            (
                codex::SOURCE_NAME,
                json!({"hook_event_name": "PreToolUse"}),
                "session_id",
            ),
            (
                kimi::SOURCE_NAME,
                json!({"hook_event_name": "Stop"}),
                "session_id",
            ),
            // A real payload always carries its cwd and workspace root
            // (`10-hooks.md:508` of the user guide grok 2.0.31 unpacks).
            (
                grok::SOURCE_NAME,
                json!({
                    "hookEventName": "pre_tool_use", "cwd": "/r", "workspaceRoot": "/r", "toolName": "t",
                }),
                "sessionId",
            ),
            (
                codewhale::SOURCE_NAME,
                json!({"event": "tool_call_before", "cwd": "/r"}),
                "session_id",
            ),
            (
                codewhale::SOURCE_NAME,
                json!({"event": "subagent_spawn", "agent_id": "a", "workspace": "/r"}),
                "session_id",
            ),
            (
                hermes::SOURCE_NAME,
                json!({"hook_event_name": "pre_tool_call"}),
                "session_id",
            ),
            (
                jcode::SOURCE_NAME,
                json!({"event": "pre_tool"}),
                "session_id",
            ),
            (
                reasonix::SOURCE_NAME,
                json!({"event": "PreToolUse", "cwd": "/r"}),
                "sessionId",
            ),
            (
                antigravity::SOURCE_NAME,
                json!({"hookEventName": "PreToolUse"}),
                "conversationId",
            ),
            (dsh::SOURCE_NAME, json!({"type": "tool_call"}), "sessionId"),
            (
                omp::SOURCE_NAME,
                json!({"type": "session_start"}),
                "sessionId",
            ),
            (
                opencode::SOURCE_NAME,
                json!({"type": "session.tool.input.started", "data": {}}),
                "sessionID",
            ),
        ];
        let failed: Vec<_> = rows
            .iter()
            .filter_map(|(source, v, key)| {
                let (decoded, logs) = stamped_decode(source, v);
                let refused =
                    matches!(decoded, Err(DecodeError::Missing { field, .. }) if field == *key);
                let noted = breadcrumbed(&logs, source, DriftKind::MissingField, &[("field", key)]);
                (!(refused && noted))
                    .then(|| format!("{source}: {decoded:?}, breadcrumbed: {noted}"))
            })
            .collect();
        assert!(failed.is_empty(), "{failed:#?}");
        let covered = rows.iter().map(|(s, ..)| *s).collect();
        assert_eq!(hook_sources(), covered, "a row per hook-decoding source");
    }

    /// A key whose absence refuses the decode breadcrumbs that absence, under the
    /// event the key belongs to or the payload's own; a key it finds leaves none.
    #[test]
    fn a_refused_key_breadcrumbs_under_its_event_or_the_payload() {
        use crate::source::drift::DriftKind;
        let obj = json!({"found": "v"});
        let read = |k: &'static str| obj.get(k).and_then(Value::as_str);
        for (context, event) in [(Some("ev"), "ev"), (None, PAYLOAD)] {
            let mut out = None;
            let logs = crate::test_capture::capture_logs(|| {
                out = Some(required_or_err("src", context, "gone", read));
            });
            assert!(
                matches!(out, Some(Err(DecodeError::Missing { field: "gone", .. }))),
                "{out:?}"
            );
            assert!(
                breadcrumbed(
                    &logs,
                    "src",
                    DriftKind::MissingField,
                    &[("event", event), ("field", "gone")]
                ),
                "{context:?}:\n{logs}"
            );
        }
        let logs = crate::test_capture::capture_logs(|| {
            assert_eq!(
                required_or_err("src", Some("ev"), "found", read).ok(),
                Some("v")
            );
        });
        assert!(
            !breadcrumbed(&logs, "src", DriftKind::MissingField, &[]),
            "{logs}"
        );
    }

    /// A payload naming no event breadcrumbs that, whichever field the
    /// source names its events in.
    #[test]
    fn every_hook_source_breadcrumbs_a_missing_event() {
        let failed: Vec<_> = hook_sources()
            .into_iter()
            .filter_map(|source| {
                let (decoded, logs) = stamped_decode(source, &json!({}));
                let refused = matches!(decoded, Err(DecodeError::Missing { context: None, .. }));
                let noted = breadcrumbed(
                    &logs,
                    source,
                    crate::source::drift::DriftKind::MissingField,
                    &[("event", PAYLOAD)],
                );
                (!(refused && noted))
                    .then(|| format!("{source}: {decoded:?}, breadcrumbed: {noted}"))
            })
            .collect();
        assert!(failed.is_empty(), "{failed:#?}");
    }

    /// An event no arm lists is refused and breadcrumbed, never decoded as
    /// a listed one's events.
    #[test]
    fn every_hook_source_breadcrumbs_an_unknown_event() {
        use crate::source::drift::DriftKind;
        use crate::source::{
            antigravity, claude_code, codewhale, codex, dsh, grok, hermes, jcode, kimi, omp,
            opencode, reasonix,
        };
        const UNKNOWN: &str = "NoSuchEvent";
        let rows = [
            (
                claude_code::SOURCE_NAME,
                json!({"hook_event_name": UNKNOWN, "session_id": "s"}),
            ),
            (
                codex::SOURCE_NAME,
                json!({"hook_event_name": UNKNOWN, "session_id": "s"}),
            ),
            (
                codex::SOURCE_NAME,
                json!({"hook_event_name": UNKNOWN, "session_id": "s", "agent_id": "c", "turn_id": "t"}),
            ),
            (
                kimi::SOURCE_NAME,
                json!({"hook_event_name": UNKNOWN, "session_id": "s"}),
            ),
            (
                grok::SOURCE_NAME,
                json!({"hookEventName": UNKNOWN, "sessionId": "s"}),
            ),
            (
                codewhale::SOURCE_NAME,
                json!({"event": UNKNOWN, "session_id": "s", "cwd": "/r"}),
            ),
            (
                hermes::SOURCE_NAME,
                json!({"hook_event_name": UNKNOWN, "session_id": "s"}),
            ),
            (
                jcode::SOURCE_NAME,
                json!({"event": UNKNOWN, "session_id": "s"}),
            ),
            (
                reasonix::SOURCE_NAME,
                json!({"event": UNKNOWN, "sessionId": "s", "cwd": "/r"}),
            ),
            (
                antigravity::SOURCE_NAME,
                json!({"hookEventName": UNKNOWN, "conversationId": "s"}),
            ),
            (dsh::SOURCE_NAME, json!({"type": UNKNOWN, "sessionId": "s"})),
            (omp::SOURCE_NAME, json!({"type": UNKNOWN, "sessionId": "s"})),
            (
                opencode::SOURCE_NAME,
                json!({"type": UNKNOWN, "data": {"sessionID": "s"}}),
            ),
        ];
        let failed: Vec<_> = rows
            .iter()
            .filter_map(|(source, v)| {
                let (decoded, logs) = stamped_decode(source, v);
                let refused = matches!(&decoded, Err(DecodeError::Unsupported { event, .. }) if event == UNKNOWN);
                let noted = breadcrumbed(&logs, source, DriftKind::UnknownEvent, &[("name", UNKNOWN)]);
                (!(refused && noted)).then(|| format!("{source}: {decoded:?}, breadcrumbed: {noted}"))
            })
            .collect();
        assert!(failed.is_empty(), "{failed:#?}");
        let covered = rows.iter().map(|(s, _)| *s).collect();
        assert_eq!(hook_sources(), covered, "a row per hook-decoding source");
    }
}
