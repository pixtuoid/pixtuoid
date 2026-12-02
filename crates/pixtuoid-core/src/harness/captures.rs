//! The committed capture corpus: where each capture's bytes live and which
//! registered source owns them, read off the tree's layout, and what they say
//! blind to the ids and clocks each run moves; and the recorder's contract
//! with its callers: its workspace, raw record, flag spellings and the wait on
//! a server either starts.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::source::registry;

/// Every `.jsonl` under `root` that this source's registry classifier takes, a
/// transcript only where its `head_filter` admits it, and its records too,
/// recursed without following a symlinked entry: what its watcher reads.
///
/// The per-entry rule is `admit::classify` and the row's head filter, shared with
/// the production watcher — the recorder COMMITS one of these files as a golden,
/// so a predicate it did not apply would let a fixture teach the decoder a shape
/// production never reads. Only the traversal is local; a file whose head is
/// still undecided holds nothing to record.
pub fn watched_under(source: &str, root: &Path) -> Vec<PathBuf> {
    use crate::source::admit::{Entry, classify};
    use crate::source::decoder::{HeadFilter, PathClassifier};
    fn walk(
        classifier: PathClassifier,
        head_filter: Option<HeadFilter>,
        dir: &Path,
        out: &mut Vec<PathBuf>,
    ) {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        for e in rd.flatten() {
            let p = e.path();
            let Ok(meta) = std::fs::symlink_metadata(&p) else {
                continue;
            };
            match classify(&meta, &p, classifier) {
                Entry::Recurse => walk(classifier, head_filter, &p, out),
                Entry::Records => out.push(p),
                Entry::Session
                    if head_filter.is_none_or(|head_filter| admits_head(&p, head_filter)) =>
                {
                    out.push(p)
                }
                _ => {}
            }
        }
    }
    fn admits_head(path: &Path, head_filter: HeadFilter) -> bool {
        let cap = crate::source::first_sight::HEAD_BYTES as u64;
        crate::source::read_bounded_bytes(path, cap)
            .is_ok_and(|head| head_filter(&head) == crate::source::decoder::HeadVerdict::Admits)
    }
    let mut out = Vec::new();
    walk(
        registry::classifier_for(source),
        registry::head_filter_for(source),
        root,
        &mut out,
    );
    out
}

/// Every session transcript of `source`'s under `root`: what [`watched_under`]
/// takes but its records.
pub(crate) fn transcripts_under(source: &str, root: &Path) -> Vec<PathBuf> {
    let classifier = registry::classifier_for(source);
    (watched_under(source, root).into_iter())
        .filter(|p| classifier(p) == crate::source::decoder::PathKind::Session)
        .collect()
}

/// Every transcript of `source`'s under a capture `dir`, sorted: the sessions
/// [`watched_under`] takes, but for the recorder's own hook payloads.
pub fn transcripts_in(source: &str, dir: &Path) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = transcripts_under(source, dir)
        .into_iter()
        .filter(|p| !crate::harness::reads::is_hook_payloads(p))
        .collect();
    found.sort();
    found
}

/// The one transcript of `source`'s under a capture `dir`, found rather than
/// named: a re-record gives it a new filename.
///
/// # Errors
///
/// Every transcript found, unless that is exactly one: a stale second one
/// beside a promoted `.new` fails here instead of being picked by directory
/// order.
pub fn transcript_in(source: &str, dir: &Path) -> Result<PathBuf, Vec<PathBuf>> {
    let mut found = transcripts_in(source, dir);
    if found.len() == 1 {
        Ok(found.remove(0))
    } else {
        Err(found)
    }
}

/// Where every recording's CLI runs. The path is FIXED and generic on purpose:
/// every payload embeds its own cwd, the decoders read it, so the strip keeps it —
/// capturing somewhere already generic is what keeps a per-run path out of the
/// bytes. The recorder prepares it; a hermetic script names files under it.
///
/// # Errors
///
/// As [`capture_root`].
pub fn capture_workspace() -> std::io::Result<PathBuf> {
    Ok(capture_root()?.join(capture_workspace_tail()))
}

/// The directory capture workspaces sit under. On Windows that is ProgramData,
/// outside every user's profile: CC reads config from each ancestor of its cwd,
/// a home's `.claude` included.
///
/// # Errors
///
/// On Windows, if the shell has no ProgramData, as in an environment cleared
/// of the host's.
pub fn capture_root() -> std::io::Result<PathBuf> {
    #[cfg(windows)]
    let root = crate::harness::host::known_folder(crate::harness::host::KnownFolder::ProgramData)?;
    #[cfg(not(windows))]
    let root = PathBuf::from("/tmp");
    Ok(root)
}

/// Where a recording's sandbox sits under the capture `root`
/// ([`capture_root`], which a test replaces), its homes among it: fixed and
/// generic as [`capture_workspace`] is, since a path a CLI writes under its
/// home rides the bytes too. Canonical, so a CLI that realpaths its home
/// records what one reading `HOME` does. Beside the workspace's base, not in
/// it: the recorder clears that base after the sandbox is made.
///
/// # Errors
///
/// If `root` cannot be resolved.
pub fn capture_sandbox(root: &Path) -> std::io::Result<PathBuf> {
    // Unix only: std's Windows form is an extended-length `\\?\` path
    // (doc.rust-lang.org/std/fs/fn.canonicalize.html), and no Windows run
    // records the corpus (`CORPUS_REFUSAL`).
    #[cfg(unix)]
    let root = std::fs::canonicalize(root)?;
    Ok(root.join(CAPTURE_SANDBOX))
}

/// [`capture_sandbox`]'s own name under the root.
const CAPTURE_SANDBOX: &str = "pixtuoid-sandbox";

/// The end every [`capture_workspace`] path has, whatever the host's root: the
/// part [`capture_base`] checks.
pub fn capture_workspace_tail() -> PathBuf {
    Path::new(CAPTURE_BASE).join(CAPTURE_PROJ)
}

/// The directory a capture workspace sits in, which a recorder clears and
/// recreates.
const CAPTURE_BASE: &str = "pixtuoid-capture";
/// The workspace's own name inside [`CAPTURE_BASE`].
const CAPTURE_PROJ: &str = "proj";

/// The base a recorder may clear for the workspace `ws`: only that of an
/// absolute path ending in [`capture_workspace_tail`], so a path an operator
/// names can clear only a directory named as [`capture_workspace`]'s base is.
pub fn capture_base(ws: &Path) -> Option<&Path> {
    (ws.is_absolute() && ws.ends_with(capture_workspace_tail()))
        .then(|| ws.parent())
        .flatten()
}

/// The command `descriptor`'s CLI answers its version to: a capture anchors
/// that version, so a row without one can't be recorded.
///
/// # Errors
///
/// If the row has no version probe.
pub fn required_version_probe(
    descriptor: &crate::source::registry::SourceDescriptor,
) -> std::io::Result<&'static [&'static str]> {
    descriptor
        .version_probe
        .ok_or_else(|| std::io::Error::other(format!("{} has no version probe", descriptor.name)))
}

/// Why this host may not write the committed corpus, which pins Unix
/// realpaths and cwds.
pub const CORPUS_REFUSAL: Option<&str> = if cfg!(unix) {
    None
} else {
    Some("the committed corpus pins Unix paths: record on macOS or Linux")
};

/// What a `--version` run answered: the first non-blank line of a successful
/// run's stdout.
pub fn version_answer(out: &std::process::Output) -> Option<String> {
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())?
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(str::to_owned)
}

/// How long a server the rig starts gets to come up.
pub const BOOT: Duration = Duration::from_secs(60);
/// How often a server that is coming up is asked whether it serves.
const POLL: Duration = Duration::from_millis(200);

/// Waits up to `within` for `ready` to answer true; an error it returns ends
/// the wait.
///
/// # Errors
///
/// `ready`'s, or that `what` never came up.
pub fn wait_until(
    what: &str,
    within: Duration,
    mut ready: impl FnMut() -> std::io::Result<bool>,
) -> std::io::Result<()> {
    let started = Instant::now();
    loop {
        if ready()? {
            return Ok(());
        }
        if started.elapsed() >= within {
            return Err(std::io::Error::other(format!("{what} never came up")));
        }
        std::thread::sleep(POLL);
    }
}

/// What the recorder writes into the [`NOTE_FILE`] of the workspace: what every
/// scripted turn reads, and what a script waits for before it replies.
pub const CAPTURE_NOTE: &str = "pong";

/// The file every capture workspace starts with, which the scripts read and a
/// permission script's refused call would delete.
pub const NOTE_FILE: &str = "NOTE.txt";

/// A capture's hook payloads, one per line as the shim sent them.
pub const HOOK_PAYLOADS: &str = "hook-payloads.jsonl";
/// A committed capture's declaration of what ran and how it was de-identified.
pub const PROVENANCE: &str = "provenance.json";
/// A raw capture's [`CaptureRecord`].
pub const CAPTURE_RECORD: &str = "capture.json";

/// Where the recorder names the dir a driver keeps its own logs in.
pub const DRIVER_DIR_ENV: &str = "PIXTUOID_CAPTURE_DRIVER_DIR";

/// The file in its [`DRIVER_DIR_ENV`] dir where a driver that gave up on its
/// turn says why, for [`CaptureRecord::give_up_reason`].
pub const GAVE_UP_NOTE: &str = "gave-up.txt";

/// How the CLI process the recorder ran for a turn exited.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProcessExit {
    /// It exited with this code.
    Exited(i32),
    /// A signal ended it.
    Signalled,
    /// The recorder's [`crate::harness::hermetic::TURN_BUDGET`] killed it.
    OutOfTime,
}

impl From<std::process::ExitStatus> for ProcessExit {
    fn from(status: std::process::ExitStatus) -> Self {
        status.code().map_or(Self::Signalled, Self::Exited)
    }
}

impl std::fmt::Display for ProcessExit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Exited(code) => write!(f, "exit {code}"),
            Self::Signalled => f.write_str("killed by a signal"),
            Self::OutOfTime => f.write_str("killed at its budget"),
        }
    }
}

/// How the step that stops a CLI's server ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerStop {
    /// How the stop exited.
    pub exit: ProcessExit,
    /// The pids the run's payloads stamped that still ran once the stop's grace
    /// ran out: a stop can exit 0 with its server up
    /// (`hermes_cli/gateway.py:2025-2040` at hermes v0.22.5).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub outlived: Vec<i32>,
}

/// The pids the hook `payloads` stamped that still run once `grace` ran out,
/// waiting no longer than the last of them takes to exit.
#[cfg(feature = "native")]
pub fn outlived(payloads: &[impl AsRef<str>], grace: Duration) -> Vec<i32> {
    use crate::source::decoder::{PID_STAMP, checked_pid};
    let pids: std::collections::BTreeSet<i32> = payloads
        .iter()
        .filter_map(|p| serde_json::from_str::<serde_json::Value>(p.as_ref()).ok())
        .filter_map(|v| v.get(PID_STAMP)?.as_i64().and_then(checked_pid))
        .collect();
    let running = || {
        pids.iter()
            .copied()
            .filter(|&p| crate::source::cc_probe::pid_alive(p))
            .collect::<Vec<_>>()
    };
    // Its one error is the grace running out, which `running` then reports.
    let _ = wait_until("the stamped processes' exit", grace, || {
        Ok(running().is_empty())
    });
    running()
}

/// What only the recorder knows about a raw (`--out`) capture.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureRecord {
    /// The workspace the CLI ran in, canonicalized.
    pub workspace: PathBuf,
    /// The CLI the recorder drove.
    pub cli: String,
    /// Its `--version`.
    pub version: String,
    /// How its turn's process exited.
    pub end: ProcessExit,
    /// Why the turn's driver gave up on it, in its own words, when it did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub give_up_reason: Option<String>,
    /// Why the recorder could not complete the capture, in one line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incomplete: Option<String>,
    /// Its second turn, for a run that had one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub second_turn: Option<SecondTurn>,
    /// How the step that stops the CLI's server ended, for a run that had one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_stop: Option<ServerStop>,
    /// Whether the note the recorder planted was still there, unchanged, once
    /// every turn exited: a refused call that deletes it did not stay refused.
    #[serde(default)]
    pub note_survived: bool,
}

impl CaptureRecord {
    /// Which of its turns the recorder's budget killed, if one did.
    pub fn killed_turn(&self) -> Option<&'static str> {
        if self.end == ProcessExit::OutOfTime {
            Some("turn")
        } else if self
            .second_turn
            .as_ref()
            .is_some_and(|r| r.end == ProcessExit::OutOfTime)
        {
            Some("second turn")
        } else {
            None
        }
    }

    /// Whether the CLI ran `shape`'s turn as scripted, and its second turn
    /// where one ran.
    pub fn exited_as_scripted(&self, shape: crate::harness::hermetic::Shape) -> bool {
        shape.exits_as_scripted(self.end)
            && self
                .second_turn
                .as_ref()
                .is_none_or(|r| shape.exits_as_scripted(r.end))
    }
}

/// A second turn, as the recorder ran it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecondTurn {
    /// How its process exited.
    pub end: ProcessExit,
}

/// The captures a module test drives itself, as `(source, scenario)`, which no
/// conformance golden can hold: omp's hook keys fold per platform, and every
/// other row is a delegation, a second sprite the one-AgentId rule refuses.
/// Exact, so a capture leaves conformance only by a reviewed line here.
pub const OUTSIDE_CONFORMANCE: &[(&str, &str)] = &[
    ("claude-code", "subagent-busy-parent-hermetic"),
    ("claude-code", "subagent-hermetic"),
    ("claude-code", "subagent-interrupt-hermetic"),
    ("claude-code", "subagent-stop-hook-fg-hermetic"),
    ("claude-code", "subagent-stop-hook-hermetic"),
    ("claude-code", "workflow-hermetic"),
    ("codewhale", "child-error-hermetic"),
    ("codex", "subagent-hermetic"),
    ("codex", "subagent-stop-hook-hermetic"),
    ("copilot", "child-error-hermetic"),
    ("copilot", "subagent-hermetic"),
    ("cursor", "background-delegation"),
    ("cursor", "delegation"),
    ("dsh", "subagent-hermetic"),
    ("grok", "background-subagent-hermetic"),
    ("grok", "subagent-hermetic"),
    ("grok", "subagent-stop-hook-hermetic"),
    ("hermes", "subagent-hermetic"),
    ("omp", "approve-hermetic"),
    ("omp", "ask-hermetic"),
    ("omp", "nested-approve-hermetic"),
    ("omp", "new-session-hermetic"),
    ("omp", "permission-hermetic"),
    ("omp", "re-ask-hermetic"),
    ("omp", "resume-hermetic"),
    ("omp", "subagent-hermetic"),
    ("omp", "tool-run-hermetic"),
    ("opencode", "subagent-hermetic"),
    ("reasonix", "explore-hermetic"),
    ("reasonix", "read-only-skill-hermetic"),
    ("reasonix", "run-skill-hermetic"),
    ("reasonix", "subagent-hermetic"),
];

/// The home of `source`'s captures, scripts and screens under the corpus.
pub(crate) fn source_home(source: &str) -> PathBuf {
    crate::harness::sources_root().join(crate::harness::module_of(source))
}

/// Where `source`'s captures sit in the corpus at `root`: the walk, the
/// recorder and the hermetic tier's derived fixtures all spell it here.
pub fn fixtures_dir(root: &Path, source: &str) -> PathBuf {
    root.join(crate::harness::module_of(source))
        .join("fixtures")
}

/// A committed capture: the directory holding its bytes and the registered
/// source the LAYOUT says owns them — never the provenance, which could lie.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Capture {
    /// The directory holding the capture's bytes and its `provenance.json`.
    pub dir: PathBuf,
    /// The registered source id that owns the bytes.
    pub source: String,
}

impl Capture {
    /// Every file of the capture, sorted ([`capture_files_under`]). Recursive:
    /// copilot and grok keep a scenario's transcript under its session
    /// directory, beside the hook payloads at the top.
    pub(crate) fn files(&self) -> Vec<PathBuf> {
        capture_files_under(&self.source, &self.dir)
    }

    /// Its `provenance.json`.
    pub fn provenance_path(&self) -> PathBuf {
        self.dir.join(PROVENANCE)
    }

    /// Whether the conformance golden snapshots it: all but [`OUTSIDE_CONFORMANCE`].
    pub fn in_conformance(&self) -> bool {
        let scenario = self.dir.file_name().unwrap_or_default().to_string_lossy();
        !OUTSIDE_CONFORMANCE.contains(&(self.source.as_str(), scenario.as_ref()))
    }
}

/// What the recorder adds to a committed file's name for the copy it writes
/// beside it, to diff rather than overwrite.
const NEW_COPY: &str = "new";

/// Where the recorder writes its copy of the committed file at `path`.
pub fn new_copy_of(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(format!(".{NEW_COPY}"));
    PathBuf::from(name)
}

/// The committed name a file at `path` is read under: the inverse of
/// [`new_copy_of`] for a copy, and the path itself for anything else.
pub fn replaced(path: &Path) -> PathBuf {
    match path.extension() {
        Some(ext) if ext == NEW_COPY => path.with_extension(""),
        _ => path.to_path_buf(),
    }
}

/// A `source` capture file's JSON units, as its pipeline frames them: a meta
/// file's whole text, one value whatever its line breaks, as the watcher reads
/// it, and any other file's non-empty lines.
pub fn wire_units<'a>(source: &str, file: &Path, text: &'a str) -> Vec<&'a str> {
    let kind = crate::harness::Drive::for_file(source, file).map(|d| d.kind());
    if kind == Some(crate::harness::FileKind::MetaFile) {
        Some(text.trim())
            .filter(|t| !t.is_empty())
            .into_iter()
            .collect()
    } else {
        text.lines().filter(|l| !l.trim().is_empty()).collect()
    }
}

/// A file's units ([`wire_units`]) that parse; the Drive reports the ones that
/// don't.
pub(crate) fn json_units(source: &str, file: &Path) -> std::io::Result<Vec<serde_json::Value>> {
    let text = std::fs::read_to_string(file)?;
    Ok((wire_units(source, file, &text).into_iter())
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect())
}

/// Where a scripted run's driver dir is copied inside its run dir, for whoever
/// diagnoses the run, and never capture data.
pub const DRIVER_COPY: &str = "driver";

/// Every regular file under `dir`, recursively, sorted: a symlink is not
/// followed and a socket, FIFO or broken link is not a file.
pub fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(d) = pending.pop() {
        for entry in std::fs::read_dir(d).into_iter().flatten().flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                pending.push(entry.path());
            } else if kind.is_file() {
                files.push(entry.path());
            }
        }
    }
    files.sort();
    files
}

/// Every `.jsonl` under `dir`, recursively, sorted, but for a run dir's
/// [`DRIVER_COPY`], which holds logs and no capture.
pub fn jsonl_files_under(dir: &Path) -> Vec<PathBuf> {
    let driver = dir.join(DRIVER_COPY);
    files_under(dir)
        .into_iter()
        .filter(|p| p.extension().is_some_and(|x| x == "jsonl") && !p.starts_with(&driver))
        .collect()
}

/// Every regular file of a `source` capture under `dir`, sorted, none through a
/// link: what its watcher reads there ([`watched_under`]), its [`HOOK_PAYLOADS`]
/// and each read transcript's meta file, but a run dir's [`DRIVER_COPY`]. The
/// recorder copies, strips, scans and replaces these; the corpus gates claim
/// them, and a wire file beside them they don't is an orphan ([`unclaimed`]).
pub fn capture_files_under(source: &str, dir: &Path) -> Vec<PathBuf> {
    let driver = dir.join(DRIVER_COPY);
    let mut files: Vec<PathBuf> = (watched_under(source, dir).into_iter())
        .filter(|p| !p.starts_with(&driver))
        .collect();
    // As `watched_under` lists none: a link beside the file it reaches would
    // list that one file under two names.
    let regular = |p: &PathBuf| std::fs::symlink_metadata(p).is_ok_and(|m| m.is_file());
    let meta_files: Vec<PathBuf> = (files.iter())
        .filter_map(|t| meta_file_of(source, t))
        .filter(regular)
        .collect();
    files.extend(meta_files);
    files.extend(Some(dir.join(HOOK_PAYLOADS)).filter(regular));
    files.sort();
    files.dedup();
    files
}

/// Each file under a corpus `root` named as wire bytes, a `.jsonl` or a
/// registered source's meta file, that no capture claims ([`capture_files_under`]),
/// sorted: nothing decodes or scans it.
pub fn unclaimed(root: &Path) -> Vec<PathBuf> {
    let claimed: std::collections::BTreeSet<PathBuf> = (captures(root).iter())
        .flat_map(|c| capture_files_under(&c.source, &c.dir))
        .collect();
    let suffixes: Vec<&str> = (registry::registered_source_names())
        .filter_map(|source| Some(registry::meta_file_for(source)?.suffix))
        .collect();
    let is_wire = |file: &Path| {
        file.extension().is_some_and(|x| x == "jsonl")
            || (file.file_name().and_then(|n| n.to_str()))
                .is_some_and(|n| suffixes.iter().any(|s| n.ends_with(s)))
    };
    (files_under(root).into_iter())
        .filter(|f| is_wire(f) && !claimed.contains(f))
        .collect()
}

/// The first sight's parent reader, `decoder::detect_parent_id`, for the
/// recorder and the tests outside the crate.
pub fn detect_parent_id(transcript: &Path, source: &str) -> Option<crate::AgentId> {
    crate::source::decoder::detect_parent_id(transcript, source)
}

/// Where `source` writes the meta file of its transcript at `transcript`, if it
/// writes one for it.
pub fn meta_file_of(source: &str, transcript: &Path) -> Option<PathBuf> {
    registry::meta_file_for(source)?.path_for(transcript)
}

/// A kind of token a CLI or the recorder mints afresh each run.
struct IdFamily {
    /// The token's name in a canonical capture.
    name: &'static str,
    /// The key whose value is the token, where only its key tells the token
    /// from a value of the same shape.
    key: Option<&'static str>,
    /// The token, or the value its `key` holds with the token as group 1, or
    /// its one group where it takes more context than a key.
    pattern: &'static str,
    /// A committed capture that carries one, under `tests/sources`.
    #[cfg_attr(not(test), expect(dead_code, reason = "its test reads the citation"))]
    seen_in: &'static str,
    /// Tokens of it two recordings of one turn minted, off the corpus's own
    /// re-records.
    #[cfg_attr(not(test), expect(dead_code, reason = "its test reads the pairs"))]
    renamed: &'static [(&'static str, &'static str)],
}

/// Every family of minted token a tier recording carries, so two recordings
/// of one turn differ in these and their clocks ([`MASKS`]) alone. Where two
/// match at once, the one that starts first wins, then the earlier row.
const ID_FAMILIES: &[IdFamily] = &[
    // The time-ordered v7 codex and grok mint included.
    IdFamily {
        name: "uuid",
        key: None,
        pattern: r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}",
        seen_in: "claude_code/fixtures/tool-run-hermetic",
        renamed: &[(
            "3a94538f-09fe-4231-8195-8e5277ac55fe",
            "5c268a10-f98f-494a-b750-92a110ad30a9",
        )],
    },
    IdFamily {
        name: "anthropic-tool-use",
        key: None,
        pattern: r"toolu_[0-9A-Za-z_-]+",
        seen_in: "claude_code/fixtures/tool-run-hermetic",
        renamed: &[("toolu_whFwVaQVHr-tJpiG", "toolu_dft8jZ_PBInjS87R")],
    },
    IdFamily {
        name: "anthropic-message",
        key: None,
        pattern: r"msg_[0-9A-Za-z_-]+",
        seen_in: "claude_code/fixtures/tool-run-hermetic",
        renamed: &[("msg_LWX8UtL2iJV4dA7e", "msg_0j52Kuc1lga-VWuW")],
    },
    // Not the wire names that hold it (`call_id`, `function_call_output`): a
    // minted id starts a word, and its tail outruns every wire name's.
    IdFamily {
        name: "openai-tool-call",
        key: None,
        pattern: r"\bcall_[0-9A-Za-z_-]{16,}",
        seen_in: "kimi/fixtures/tool-run-hermetic",
        renamed: &[
            ("call_orvKmWb1fXgIDLfw", "call_2Xs85giJlWCQx58K"),
            (
                "call_00_CsfLiRTSh5dPH4PAwUsZ5285",
                "call_00_DLuPvdg14pUXhocfirg30399",
            ),
        ],
    },
    IdFamily {
        name: "claude-code-subagent",
        key: None,
        pattern: r"\ba[0-9a-f]{16}\b",
        seen_in: "claude_code/fixtures/subagent-hermetic",
        renamed: &[("agent-a8074a27caeedb715", "agent-a615cb511b5899d39")],
    },
    IdFamily {
        name: "opencode-session",
        key: None,
        pattern: r"ses_[0-9A-Za-z]{26}",
        seen_in: "opencode/fixtures/tool-run-hermetic",
        renamed: &[(
            "ses_eabb87c3cffeVHXkPkR0sAM6MD",
            "ses_eab5376a1ffezRy0f5TzOmUH7a",
        )],
    },
    IdFamily {
        name: "codewhale-session",
        key: None,
        pattern: r"\bsess_[0-9a-f]{8}\b",
        seen_in: "codewhale/fixtures/tool-run-hermetic",
        renamed: &[("sess_45ce9c9f", "sess_411948cd")],
    },
    IdFamily {
        name: "codewhale-subagent",
        key: None,
        pattern: r"\bagent_[0-9a-f]{8}\b",
        seen_in: "codewhale/fixtures/child-error-hermetic",
        renamed: &[("agent_7ca434ad", "agent_66a9c2b8")],
    },
    IdFamily {
        name: "reasonix-session-start",
        key: None,
        pattern: r"\d{8}-\d{6}\.\d{9}",
        seen_in: "reasonix/fixtures/tool-run-hermetic",
        renamed: &[(
            "20261019-063638.389045000-deepseek-v4-flash",
            "20261019-162745.781162000-deepseek-v4-flash",
        )],
    },
    IdFamily {
        name: "hermes-session",
        key: None,
        pattern: r"\blocal-[0-9a-f]{64}\b",
        seen_in: "hermes/fixtures/tool-run-hermetic",
        renamed: &[(
            "local-b65b0c6b008cbf991f9bba7c89ed68d89e5aefca3f897033db205cca4ca90bcf",
            "local-33495004b27dda4f734c247e04b46ed7abebc24f60b73816ea6120625359848e",
        )],
    },
    // `new_session_id`'s timestamped id (`session_rules/session_ids.py:56-60` at
    // v0.23.3), which a delegated child carries, where a gateway-bound session
    // carries `hermes-session`'s derived `local-` id
    // (`persistence/authority/bindings.py:47-49` at v0.23.3).
    IdFamily {
        name: "hermes-stamped-session",
        key: None,
        pattern: r"\b\d{8}_\d{6}_[0-9a-f]{6}\b",
        seen_in: "hermes/fixtures/subagent-hermetic",
        renamed: &[("20261126_194013_a9c9d3", "20261126_194423_9a85d1")],
    },
    // Codex's and omp's.
    IdFamily {
        name: "session-file-start",
        key: None,
        pattern: r"\d{4}-\d\d-\d\dT\d\d-\d\d-\d\d(?:-\d{3}Z)?",
        seen_in: "codex/fixtures/subagent-hermetic",
        renamed: &[
            (
                "rollout-2026-10-18T22-11-05-x",
                "rollout-2026-10-20T00-47-42-x",
            ),
            ("2026-10-19T22-12-48-510Z_x", "2026-10-20T07-52-32-773Z_x"),
        ],
    },
    IdFamily {
        name: "omp-entry",
        key: Some("id"),
        pattern: r#""([0-9a-f]{8})""#,
        seen_in: "omp/fixtures/tool-run-hermetic",
        renamed: &[
            (
                r#"{"type":"message","id":"192c3137"}"#,
                r#"{"type":"message","id":"a891de2d"}"#,
            ),
            (
                r#"{"type":"custom","customType":"tool_approval_requested","data":{},"id":"8e001662"}"#,
                r#"{"type":"custom","customType":"tool_approval_requested","data":{},"id":"7e7820d2"}"#,
            ),
        ],
    },
    IdFamily {
        name: "shim-pid",
        key: Some(crate::source::decoder::PID_STAMP),
        pattern: r"(\d+)",
        seen_in: "dsh/fixtures/tool-run-hermetic",
        renamed: &[(r#"{"_pid":56875}"#, r#"{"_pid":42895}"#)],
    },
    // A port the orchestrator picks free.
    IdFamily {
        name: "openclaw-gateway-port",
        key: Some(crate::source::openclaw::GATEWAY_PORT_FIELD),
        pattern: r"(\d+)",
        seen_in: "openclaw/fixtures/tool-run-hermetic",
        renamed: &[(r#"{"gatewayPort":55736}"#, r#"{"gatewayPort":63297}"#)],
    },
];

/// A kind of token a re-record moves.
struct Mask {
    /// Its name in a canonical capture.
    name: String,
    /// Its token, or the token's group 1.
    re: regex::Regex,
    /// Whether two recordings must share which of its tokens are equal: a
    /// minted id's pairings are evidence, a clock's are not.
    numbered: bool,
}

/// Every token a re-record moves: each [`ID_FAMILIES`] row, then the clocks,
/// the hook's forwarded-at stamp
/// ([`FORWARDED_AT_STAMP`](crate::source::decoder::FORWARDED_AT_STAMP)) and
/// each transcript write stamp the strip keeps
/// ([`WRITE_STAMPS`](super::reads::WRITE_STAMPS)). A write-stamp row matches
/// its key at any depth, in every file of the capture, where the strip may have
/// blanked a field of that name, so its value pattern refuses the blank.
static MASKS: std::sync::LazyLock<Vec<Mask>> = std::sync::LazyLock::new(|| {
    use crate::source::decoder::FORWARDED_AT_STAMP;
    let minted = ID_FAMILIES.iter().map(|f| {
        let pattern = match f.key {
            Some(key) => format!(r#""{key}":{}"#, f.pattern),
            None => f.pattern.to_owned(),
        };
        (f.name.to_owned(), pattern, true)
    });
    let shim = (
        "shim-clock".to_owned(),
        format!(r#""{FORWARDED_AT_STAMP}":(\d+)"#),
        false,
    );
    let stamps = super::reads::WRITE_STAMPS
        .iter()
        .map(|&(_, key, spelling)| {
            let pattern = format!(r#""{key}":{}"#, spelling.value_pattern());
            (format!("{key}:{spelling:?}"), pattern, false)
        });
    minted
        .chain([shim])
        .chain(stamps)
        .map(|(name, pattern, numbered)| Mask {
            name,
            re: regex::Regex::new(&pattern).expect("every mask compiles"),
            numbered,
        })
        .collect()
});

/// `text` with each token a [`MASKS`] row matches replaced by what `name`
/// makes of that row and the token.
fn with_masks_named(text: &str, mut name: impl FnMut(usize, &str) -> String) -> String {
    let mut found: Vec<(usize, usize, usize)> = MASKS
        .iter()
        .enumerate()
        .flat_map(|(row, Mask { re, .. })| {
            re.captures_iter(text).filter_map(move |c| {
                let token = c.get(1).or_else(|| c.get(0))?;
                Some((token.start(), row, token.end()))
            })
        })
        .collect();
    found.sort_unstable();
    let (mut out, mut at) = (String::new(), 0);
    for (start, row, end) in found {
        if start < at {
            continue;
        }
        out.push_str(&text[at..start]);
        out.push_str(&name(row, &text[start..end]));
        at = end;
    }
    out.push_str(&text[at..]);
    out
}

/// A capture's files up to the tokens `MASKS` names: each file's path from
/// `dir` and its text, each such token in either replaced by `⟨name#n⟩`, `n`
/// its row's order of first appearance across the capture, so one numbering is
/// the one bijection two recordings must share, or by `⟨name⟩` for a row whose
/// pairings are no evidence (`Mask::numbered`). Files are walked in the order
/// of their paths, then their texts, with tokens masked, as a raw sort would
/// order two id-named session dirs at random; none when two files tie there,
/// as only their masked tokens tell them apart. Then `reads`, a
/// record's reads keyed by each file's path from `dir`
/// ([`Recorded::sentinel_reads`](super::provenance::Recorded::sentinel_reads)),
/// rekeyed by that file's numbered path; a key naming no file stays as it is.
///
/// # Errors
///
/// If a file cannot be read.
pub fn canonical_capture(
    source: &str,
    dir: &Path,
    reads: &BTreeMap<String, BTreeSet<String>>,
) -> std::io::Result<Option<Canonical>> {
    let flat = |row: usize| format!("⟨{}⟩", MASKS[row].name);
    let masked = |text: &str| with_masks_named(text, |row, _| flat(row));
    let mut files = Vec::new();
    for file in capture_files_under(source, dir) {
        let path = slashed_under(dir, &file)?;
        let text = std::fs::read_to_string(&file)?;
        files.push(((masked(&path), masked(&text)), (path, text)));
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    if files.windows(2).any(|w| w[0].0 == w[1].0) {
        return Ok(None);
    }
    let mut seen: Vec<std::collections::HashMap<String, usize>> =
        MASKS.iter().map(|_| Default::default()).collect();
    let mut numbered = |text: &str| {
        with_masks_named(text, |row, token| {
            if !MASKS[row].numbered {
                return flat(row);
            }
            let next = seen[row].len();
            let n = *seen[row].entry(token.to_owned()).or_insert(next);
            format!("⟨{}#{n}⟩", MASKS[row].name)
        })
    };
    let mut names = BTreeMap::new();
    let files = files
        .into_iter()
        .map(|(_, (path, text))| {
            let named = numbered(&path);
            names.insert(path, named.clone());
            (named, numbered(&text))
        })
        .collect();
    let reads = reads
        .iter()
        .map(|(file, read)| (names.get(file).unwrap_or(file).clone(), read.clone()))
        .collect();
    Ok(Some((files, reads)))
}

/// [`canonical_capture`]'s answer: each file's path and text, then the reads.
pub type Canonical = (Vec<(String, String)>, BTreeMap<String, BTreeSet<String>>);

/// `path` from `base`, its components `/`-joined as every host's checkout
/// spells them.
///
/// # Errors
///
/// Where `path` is not under `base`: no spelling of it is the checkout's.
pub fn slashed_under(base: &Path, path: &Path) -> std::io::Result<String> {
    let under = path.strip_prefix(base).map_err(|_| {
        std::io::Error::other(format!(
            "{} is not under {}",
            path.display(),
            base.display()
        ))
    })?;
    Ok(under
        .components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/"))
}

/// THE enumeration of committed captures under a `tests/sources` tree, from the
/// layout alone: every `<module>/fixtures/<scenario>/`, owned by the source the
/// module spells (the inverse of [`crate::harness::module_of`]). The provenance
/// gates walk it and the recorder re-strips it, so a fix lands on the whole
/// population. `decode/` holds hand-built decoder inputs, not captures.
pub fn captures(root: &Path) -> Vec<Capture> {
    fn dirs(dir: &Path) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        out.sort();
        out
    }
    let mut out = Vec::new();
    for home in dirs(root) {
        let module = home.file_name().unwrap_or_default().to_string_lossy();
        if module == "decode" {
            continue;
        }
        let source = crate::harness::source_of(&module);
        out.extend(
            dirs(&fixtures_dir(root, &source))
                .into_iter()
                .map(|dir| Capture {
                    dir,
                    source: source.clone(),
                }),
        );
    }
    out.sort_by(|a, b| a.dir.cmp(&b.dir));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_recordings_sandbox_is_fixed_canonical_and_outside_the_workspace_base() {
        let root = capture_root().expect("the capture root");
        let sandbox = capture_sandbox(&root).expect("the sandbox");
        assert_eq!(
            capture_sandbox(&root).expect("again"),
            sandbox,
            "no per-run part"
        );
        #[cfg(unix)]
        {
            let parent = sandbox.parent().expect("under the capture root");
            assert_eq!(
                std::fs::canonicalize(parent).expect("the root exists"),
                parent,
                "a CLI that realpaths its home records what one reading it does"
            );
        }
        // dunce, not std: std's Windows form is `\\?\`, which the sandbox never
        // starts with, so the assert below would hold whatever the sandbox was.
        let base = capture_base(&capture_workspace().expect("the workspace"))
            .and_then(|b| Some(dunce::canonicalize(b.parent()?).ok()?.join(b.file_name()?)))
            .expect("the workspace base");
        assert!(
            !sandbox.starts_with(&base),
            "the recorder clears {} after the sandbox is made",
            base.display()
        );
    }

    /// `sort` reads its stdin to the end before it writes, on every host.
    #[cfg(feature = "native")]
    #[test]
    fn only_a_stamped_process_still_running_outlives_its_grace() {
        let mut child = std::process::Command::new("sort")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .expect("sort runs");
        let pid = child.id();
        let payloads = [
            format!(r#"{{"hook_event_name":"a","_pid":{pid}}}"#),
            format!(r#"{{"hook_event_name":"b","_pid":{pid}}}"#),
            r#"{"hook_event_name":"c","_pid":0}"#.to_owned(),
            r#"{"hook_event_name":"d"}"#.to_owned(),
            "not json".to_owned(),
        ];
        let pid = i32::try_from(pid).expect("a pid");
        assert_eq!(outlived(&payloads, Duration::ZERO), [pid]);
        drop(child.stdin.take());
        child.wait().expect("sort exits");
        assert_eq!(
            outlived(&payloads, Duration::from_secs(5)),
            Vec::<i32>::new()
        );
    }

    /// A capture of `files`, each `(path, text)`, read canonical.
    fn canonical(files: &[(&str, &str)]) -> Option<Vec<(String, String)>> {
        let d = tempfile::tempdir().expect("tempdir");
        for (path, text) in files {
            let to = d.path().join(path);
            std::fs::create_dir_all(to.parent().expect("parent")).expect("mkdir");
            std::fs::write(to, text).expect("write");
        }
        canonical_capture("claude-code", d.path(), &BTreeMap::new())
            .expect("readable")
            .map(|(files, _)| files)
    }

    fn same_up_to_masks(old: &[(&str, &str)], new: &[(&str, &str)]) -> bool {
        let old = canonical(old);
        old.is_some() && old == canonical(new)
    }

    fn refs(files: &[(String, String)]) -> Vec<(&str, &str)> {
        files
            .iter()
            .map(|(p, t)| (p.as_str(), t.as_str()))
            .collect()
    }

    const U1: &str = "3e335f66-3b4f-473b-abf2-5b7cb52d7a0d";
    const U2: &str = "4f446a77-4c5a-584c-bca3-6c8dc63e8b1e";
    const U3: &str = "5a557b88-5d6b-695d-cdb4-7d9ed74f9c2f";

    /// A record's read keyed by an id-named file: two runs name it apart, and
    /// up to its masks it is one read.
    #[test]
    fn a_read_renames_with_the_file_it_names() {
        let canonical_with_read = |id: &str| {
            let d = tempfile::tempdir().expect("tempdir");
            let file = format!("s/{id}.jsonl");
            std::fs::create_dir_all(d.path().join("s")).expect("mkdir");
            std::fs::write(d.path().join(&file), format!(r#"{{"id":"{id}"}}"#)).expect("write");
            let reads = BTreeMap::from([(file, BTreeSet::from(["1:/x".to_owned()]))]);
            canonical_capture("claude-code", d.path(), &reads)
                .expect("readable")
                .expect("canonical")
        };
        let (files, reads) = canonical_with_read(U1);
        assert_eq!((files, reads.clone()), canonical_with_read(U2));
        assert!(!reads.keys().any(|k| k.contains(U1)), "{reads:?}");
    }

    #[test]
    fn a_file_name_renames_with_the_ids_inside_it() {
        let file = |name: &str, holds: &str| {
            vec![(format!("s/{name}.jsonl"), format!(r#"{{"id":"{holds}"}}"#))]
        };
        let old = file(U1, U1);
        assert!(same_up_to_masks(&refs(&old), &refs(&file(U2, U2))));
        assert!(
            !same_up_to_masks(&refs(&old), &refs(&file(U2, U3))),
            "the file is named for one session and holds another"
        );
    }

    #[test]
    fn two_ids_renamed_to_one_or_one_to_two_is_no_bijection() {
        let two = format!(r#"{{"a":"{U1}","b":"{U2}"}}"#);
        let one = format!(r#"{{"a":"{U3}","b":"{U3}"}}"#);
        assert!(!same_up_to_masks(
            &[("h.jsonl", &two)],
            &[("h.jsonl", &one)]
        ));
        assert!(!same_up_to_masks(
            &[("h.jsonl", &one)],
            &[("h.jsonl", &two)]
        ));
        let swapped = format!(r#"{{"a":"{U3}","b":"{U1}"}}"#);
        assert!(
            same_up_to_masks(&[("h.jsonl", &two)], &[("h.jsonl", &swapped)]),
            "U2 may take U1's old name"
        );
    }

    #[test]
    fn a_two_session_capture_whose_dirs_swap_raw_order_reads_the_same() {
        let dir = crate::harness::sources_root().join("grok/fixtures/subagent-hermetic");
        let old: Vec<(String, String)> = jsonl_files_under(&dir)
            .into_iter()
            .map(|f| {
                let path = f.strip_prefix(&dir).expect("under").to_string_lossy();
                let text = std::fs::read_to_string(&f).expect("read");
                (path.replace('\\', "/"), text)
            })
            .collect();
        let mut sessions: Vec<&str> = old
            .iter()
            .filter_map(|(path, _)| path.split_once('/').map(|(session, _)| session))
            .collect();
        sessions.dedup();
        assert!(
            sessions.len() >= 2,
            "a parent and a child session: {sessions:?}"
        );
        // The rename that sorts the dirs in reverse: the first takes the last name.
        let renamed = |text: &str| {
            sessions
                .iter()
                .enumerate()
                .fold(text.to_owned(), |text, (i, id)| {
                    text.replace(
                        id,
                        &format!("{:08x}-0000-4000-8000-000000000000", sessions.len() - i),
                    )
                })
        };
        let new: Vec<(String, String)> = old
            .iter()
            .map(|(path, text)| (renamed(path), renamed(text)))
            .collect();
        assert!(same_up_to_masks(&refs(&old), &refs(&new)));
    }

    #[test]
    fn files_only_their_ids_tell_apart_have_no_canonical_form() {
        let a = format!("{U1}.jsonl");
        let b = format!("{U2}.jsonl");
        assert_eq!(canonical(&[(&a, "{}"), (&b, "{}")]), None);
        assert!(
            canonical(&[(&a, r#"{"role":"parent"}"#), (&b, r#"{"role":"child"}"#)]).is_some(),
            "their texts tell them apart"
        );
    }

    #[test]
    fn a_file_more_or_a_text_changed_is_another_capture() {
        let old = [("h.jsonl", r#"{"model":"deepseek-flash"}"#)];
        assert!(!same_up_to_masks(&old, &[old[0], ("z.jsonl", "{}")]));
        assert!(
            !same_up_to_masks(&old, &[("h.jsonl", r#"{"model":"deepseek-fresh"}"#)]),
            "text no family names, even renamed one for one"
        );
        assert!(
            !same_up_to_masks(
                &[("h.jsonl", r#"{"sessionId":"session-q7Hk29Lm4QpZ"}"#)],
                &[("h.jsonl", r#"{"sessionId":"session-r8Il30Mn5RqA"}"#)]
            ),
            "an id-like token outside the table"
        );
    }

    #[test]
    fn a_token_one_family_starts_wins_over_another_nested_in_it() {
        // A message id's tail holding a uuid, the earlier row.
        assert!(same_up_to_masks(
            &[(
                "h.jsonl",
                r#"{"id":"msg_Q-01234567-89ab-cdef-0123-456789abcdef"}"#
            )],
            &[(
                "h.jsonl",
                r#"{"id":"msg_Z-fedcba98-7654-3210-fedc-ba9876543210"}"#
            )]
        ));
    }

    #[test]
    fn a_wire_name_that_holds_call_is_text_not_an_id() {
        for name in [
            "call_id",
            "tool_call_id",
            "tool_call_update",
            "function_call_output",
            "custom_tool_call_output",
        ] {
            let was = format!(r#"{{"{name}":1}}"#);
            let now = format!(r#"{{"{}x":1}}"#, &name[..name.len() - 1]);
            assert!(
                !same_up_to_masks(&[("h.jsonl", &was)], &[("h.jsonl", &now)]),
                "{name}"
            );
        }
        assert!(
            !same_up_to_masks(
                &[("h.jsonl", r#"{"tool":"recall_0123456789abcdef"}"#)],
                &[("h.jsonl", r#"{"tool":"recall_0123456789abcdex"}"#)]
            ),
            "a word that holds call_ is no id"
        );
    }

    #[test]
    fn each_family_renames_what_two_recordings_minted() {
        for (family, Mask { re: pattern, .. }) in ID_FAMILIES.iter().zip(MASKS.iter()) {
            assert!(!family.renamed.is_empty(), "{}: no pair", family.name);
            for (was, now) in family.renamed {
                assert!(
                    pattern.is_match(was) && pattern.is_match(now),
                    "{}: {was} or {now} is not its token",
                    family.name
                );
                assert!(
                    same_up_to_masks(&[("h.jsonl", was)], &[("h.jsonl", now)]),
                    "{}: {was} -> {now}",
                    family.name
                );
            }
        }
    }

    #[test]
    fn every_id_family_is_carried_by_the_capture_it_cites() {
        for (family, Mask { re: pattern, .. }) in ID_FAMILIES.iter().zip(MASKS.iter()) {
            let capture = crate::harness::sources_root().join(family.seen_in);
            let carried = jsonl_files_under(&capture).iter().any(|f| {
                pattern.is_match(&slashed_under(&capture, f).expect("under"))
                    || pattern.is_match(&std::fs::read_to_string(f).expect("read"))
            });
            assert!(carried, "{}: {} carries none", family.name, family.seen_in);
        }
    }

    /// The strip blanks an unread number to `0`, so a stamp a re-record
    /// un-blanks is a change, not a clock that moved.
    #[test]
    fn a_blanked_numeric_stamp_is_no_clock() {
        let blank = [("t.jsonl", r#"{"timestamp_us":0}"#)];
        let stamped = [("t.jsonl", r#"{"timestamp_us":1795429878652539}"#)];
        assert!(!same_up_to_masks(&blank, &stamped));
        assert!(same_up_to_masks(
            &stamped,
            &[("t.jsonl", r#"{"timestamp_us":1795429878652540}"#)]
        ));
    }

    /// A clock's tick splits a re-record's lines across its boundary wherever
    /// it falls, so which lines share one is no evidence.
    #[test]
    fn lines_that_share_a_clock_tick_need_not_share_it_again() {
        use crate::source::decoder::FORWARDED_AT_STAMP;
        for (key, at, next) in [
            (
                "created_at",
                r#""2026-11-23T04:47:14Z""#,
                r#""2026-11-23T04:47:15Z""#,
            ),
            ("timestamp_us", "1795429878652539", "1795429878652540"),
            (FORWARDED_AT_STAMP, "1795409234391", "1795409234392"),
        ] {
            let line = |stamp: &str| format!(r#"{{"{key}":{stamp}}}"#);
            let shared = format!("{}\n{}", line(at), line(at));
            let split = format!("{}\n{}", line(at), line(next));
            assert!(
                same_up_to_masks(&[("s/t.jsonl", &shared)], &[("s/t.jsonl", &split)]),
                "{key}"
            );
        }
    }

    /// A re-record moves every clock a capture keeps, so a run that moved
    /// only its ids and clocks reads as unchanged.
    #[test]
    fn every_kept_clock_is_masked_whole() {
        use crate::harness::reads::{WRITE_STAMPS, is_hook_payloads};
        use crate::source::decoder::FORWARDED_AT_STAMP;
        const HOOKS: &str = "the hook streams";
        let mut kept: BTreeSet<&str> = BTreeSet::new();
        for capture in captures(&crate::harness::sources_root()) {
            let write_stamp = WRITE_STAMPS.iter().find(|(s, ..)| *s == capture.source);
            for file in jsonl_files_under(&capture.dir) {
                let (keeper, key) = match write_stamp {
                    _ if is_hook_payloads(&file) => (HOOKS, FORWARDED_AT_STAMP),
                    Some(&(source, key, _)) => (source, key),
                    None => continue,
                };
                for line in std::fs::read_to_string(&file).expect("read").lines() {
                    let v: serde_json::Value = serde_json::from_str(line).expect("json");
                    let stamp = match &v[key] {
                        serde_json::Value::String(s) if !s.is_empty() => s.clone(),
                        serde_json::Value::Number(n) => n.to_string(),
                        _ => continue,
                    };
                    let mut masked = Vec::new();
                    with_masks_named(line, |_, token| {
                        masked.push(token.to_owned());
                        String::new()
                    });
                    assert!(
                        masked.contains(&stamp),
                        "{}: its {key} {stamp} is not masked whole",
                        file.display()
                    );
                    kept.insert(keeper);
                }
            }
        }
        let keepers = WRITE_STAMPS.iter().map(|&(source, ..)| source);
        for keeper in keepers.chain([HOOKS]) {
            assert!(
                kept.contains(keeper),
                "no committed capture keeps a clock of {keeper}"
            );
        }
    }

    #[test]
    fn a_path_under_its_base_is_slash_joined_and_one_elsewhere_has_no_spelling() {
        let base = Path::new("root");
        assert_eq!(
            slashed_under(base, &base.join("s").join("h.jsonl")).expect("under"),
            "s/h.jsonl"
        );
        assert!(slashed_under(base, Path::new("elsewhere/h.jsonl")).is_err());
    }

    #[test]
    fn a_wait_ends_on_ready_on_its_error_or_past_its_budget() {
        let mut asked = 0;
        let ready = wait_until("x", BOOT, || {
            asked += 1;
            Ok(asked == 2)
        });
        assert!(ready.is_ok() && asked == 2);
        let failed = wait_until("x", BOOT, || Err(std::io::Error::other("exited")));
        assert_eq!(failed.expect_err("its error").to_string(), "exited");
        let late = wait_until("x", Duration::ZERO, || Ok(false));
        assert_eq!(late.expect_err("past").to_string(), "x never came up");
    }

    #[test]
    fn only_a_capture_workspace_names_a_base_to_clear() {
        let ws = capture_workspace().expect("the workspace");
        assert_eq!(capture_base(&ws), ws.parent());
        let root = std::env::temp_dir();
        let named = root.join(CAPTURE_BASE).join(CAPTURE_PROJ);
        assert_eq!(
            capture_base(&named),
            Some(root.join(CAPTURE_BASE).as_path())
        );
        assert_eq!(
            capture_base(&root.join("proj")),
            None,
            "its parent is the operator's"
        );
        assert_eq!(
            capture_base(&Path::new(CAPTURE_BASE).join(CAPTURE_PROJ)),
            None,
            "relative"
        );
    }

    #[test]
    fn a_version_is_the_first_line_a_successful_run_printed() {
        let ran = |ok: bool, stdout: &str| std::process::Output {
            status: if ok {
                std::process::ExitStatus::default()
            } else {
                failed()
            },
            stdout: stdout.into(),
            stderr: Vec::new(),
        };
        assert_eq!(
            version_answer(&ran(true, "\n 2.0.1 \nbuilt today\n")).as_deref(),
            Some("2.0.1")
        );
        assert_eq!(
            version_answer(&ran(true, " \n")),
            None,
            "it printed nothing"
        );
        assert_eq!(version_answer(&ran(false, "2.0.1\n")), None, "it failed");
    }

    fn failed() -> std::process::ExitStatus {
        #[cfg(unix)]
        use std::os::unix::process::ExitStatusExt;
        #[cfg(windows)]
        use std::os::windows::process::ExitStatusExt;
        // A Unix raw status is a wait(2) word, exit code in its high byte; a
        // Windows one is the exit code itself.
        std::process::ExitStatus::from_raw(if cfg!(unix) { 1 << 8 } else { 1 })
    }

    #[test]
    fn the_walk_scales_past_the_size_that_broke_the_shell_version() {
        // No pipe here — this pins the SHAPE, not a buffer size.
        let d = tempfile::tempdir().expect("tempdir");
        for i in 0..1200 {
            std::fs::write(d.path().join(format!("f{i}.jsonl")), "{}").expect("write");
        }
        assert_eq!(transcripts_under("claude-code", d.path()).len(), 1200);
    }

    // Unix-only: creating a directory symlink on Windows needs a separate API and
    // a privilege this suite does not assume, and asserting without one made the
    // test claim a platform it never exercised.
    #[cfg(unix)]
    #[test]
    fn the_walk_does_not_follow_a_directory_symlink() {
        let d = tempfile::tempdir().expect("tempdir");
        let real = d.path().join("real");
        std::fs::create_dir(&real).expect("mkdir");
        std::fs::write(real.join("a.jsonl"), "{}").expect("write");
        std::os::unix::fs::symlink(&real, d.path().join("link")).expect("symlink");
        assert_eq!(
            transcripts_under("claude-code", d.path()).len(),
            1,
            "the symlinked copy must not be walked twice"
        );
    }

    #[test]
    fn the_walk_applies_the_sources_own_classifier() {
        // grok writes five jsonl siblings per session; one is the transcript.
        let d = tempfile::tempdir().expect("tempdir");
        for name in ["updates.jsonl", "rewind_points.jsonl", "notes.txt"] {
            std::fs::write(d.path().join(name), "{}").expect("write");
        }
        let got = transcripts_under("grok", d.path());
        assert_eq!(got.len(), 1, "only the transcript is admitted, got {got:?}");
        assert!(got[0].ends_with("updates.jsonl"));
    }

    #[test]
    fn the_walk_applies_the_sources_own_head_filter() {
        // omp's change journal shares its subagents' directory and path shape.
        let d = tempfile::tempdir().expect("tempdir");
        let header = "{\"type\":\"session\",\"id\":\"01a1dfbc\",\"cwd\":\"/p\"}\n";
        std::fs::write(d.path().join("Reader.jsonl"), header).expect("write");
        std::fs::write(d.path().join("changes.jsonl"), "{\"type\":\"call\"}\n").expect("write");
        std::fs::write(d.path().join("born.jsonl"), "{\"type\":\"title\"}\n").expect("write");
        let got = transcripts_under("omp", d.path());
        assert_eq!(got, [d.path().join("Reader.jsonl")]);
    }

    /// A corpus's unclaimed wire files are each `.jsonl`, and each file named as
    /// a meta file, that no capture claims: one dropped beside the captures, one
    /// a capture's source refuses, a meta file no transcript has. The recorder's
    /// `.new` copies and a file of another name are no wire bytes.
    #[test]
    fn a_corpus_lists_the_wire_files_no_capture_claims() {
        let write = |path: &Path| {
            std::fs::create_dir_all(path.parent().expect("a parent")).expect("mkdir");
            std::fs::write(path, "{}\n").expect("write");
        };
        let root = tempfile::tempdir().expect("tempdir");
        let cc = fixtures_dir(root.path(), "claude-code");
        let subagents = cc.join("s/r/subagents");
        let logs = fixtures_dir(root.path(), "antigravity").join("s/c/.system_generated/logs");
        for path in [
            cc.join("loose.jsonl"),
            cc.join("s").join(PROVENANCE),
            cc.join("s").join(HOOK_PAYLOADS),
            cc.join("s").join(format!("{HOOK_PAYLOADS}.new")),
            cc.join("s/r.jsonl"),
            cc.join("s/r.jsonl.new"),
            cc.join("s/.DS_Store"),
            subagents.join("agent-a1.jsonl"),
            subagents.join("agent-a1.meta.json"),
            subagents.join("agent-a1.meta.json.new"),
            subagents.join("agent-a2.meta.json"),
            logs.join("transcript.jsonl"),
            logs.join("transcript_full.jsonl"),
        ] {
            write(&path);
        }
        assert_eq!(
            unclaimed(root.path()),
            [
                logs.join("transcript_full.jsonl"),
                cc.join("loose.jsonl"),
                subagents.join("agent-a2.meta.json"),
            ]
        );
    }

    #[test]
    fn a_new_copy_is_read_under_the_name_it_replaces() {
        for committed in ["s/x.jsonl", "s/agent-a1.meta.json"].map(Path::new) {
            assert_eq!(replaced(committed), committed);
            assert_eq!(replaced(&new_copy_of(committed)), committed);
        }
    }

    /// A meta file is one value whatever its line breaks, as the watcher reads
    /// it: every census reads its fields.
    #[test]
    fn a_meta_file_split_over_lines_reads_as_its_one_value() {
        let d = tempfile::tempdir().expect("tempdir");
        let meta = d.path().join("r/subagents/agent-a1.meta.json");
        std::fs::create_dir_all(meta.parent().expect("a parent")).expect("mkdir");
        let value = serde_json::json!({"requestShape": "foreground", "toolUseId": "toolu_a"});
        std::fs::write(&meta, serde_json::to_string_pretty(&value).expect("json")).expect("write");
        assert_eq!(json_units("claude-code", &meta).expect("readable"), [value]);
    }

    /// A capture's files are what its source's watcher reads, its hook payloads
    /// and each read transcript's meta file: a file the classifier refuses, a
    /// meta file no transcript has and a run's driver copy are none of them.
    #[test]
    fn a_captures_files_are_what_its_watcher_reads_its_hooks_and_their_meta_files() {
        let write = |path: &Path| {
            std::fs::create_dir_all(path.parent().expect("a parent")).expect("mkdir");
            std::fs::write(path, "{}\n").expect("write");
        };
        let d = tempfile::tempdir().expect("tempdir");
        let logs = d.path().join("s/.system_generated/logs");
        for path in [
            logs.join("transcript.jsonl"),
            logs.join("transcript_full.jsonl"),
            d.path().join(HOOK_PAYLOADS),
        ] {
            write(&path);
        }
        assert_eq!(
            capture_files_under("antigravity", d.path()),
            [d.path().join(HOOK_PAYLOADS), logs.join("transcript.jsonl")]
        );
        let d = tempfile::tempdir().expect("tempdir");
        let subagents = d.path().join("r/subagents");
        for path in [
            d.path().join("r.jsonl"),
            subagents.join("agent-a1.jsonl"),
            subagents.join("agent-a1.meta.json"),
            subagents.join("agent-a2.meta.json"),
            d.path().join(DRIVER_COPY).join("log.jsonl"),
            d.path().join(HOOK_PAYLOADS),
        ] {
            write(&path);
        }
        assert_eq!(
            capture_files_under("claude-code", d.path()),
            [
                d.path().join(HOOK_PAYLOADS),
                subagents.join("agent-a1.jsonl"),
                subagents.join("agent-a1.meta.json"),
                d.path().join("r.jsonl"),
            ]
        );
    }

    #[test]
    fn a_capture_lists_only_the_transcripts_its_source_admits_sorted() {
        // Enough sessions, created last-first, that only a sort lists them as
        // expected; grok's sibling in each is no transcript.
        let d = tempfile::tempdir().expect("tempdir");
        let sessions: Vec<String> = (0..16).map(|i| format!("s{i:02}")).collect();
        for session in sessions.iter().rev() {
            std::fs::create_dir_all(d.path().join(session)).expect("mkdir");
            for name in ["updates.jsonl", "rewind_points.jsonl"] {
                std::fs::write(d.path().join(session).join(name), "{}").expect("write");
            }
        }
        let want: Vec<PathBuf> = (sessions.iter())
            .map(|s| d.path().join(s).join("updates.jsonl"))
            .collect();
        assert_eq!(transcripts_in("grok", d.path()), want);
    }

    #[test]
    fn a_capture_has_one_transcript_or_says_what_it_found() {
        // codex admits every path, so only the hook-payloads rule keeps its hooks out.
        let d = tempfile::tempdir().expect("tempdir");
        assert_eq!(transcript_in("codex", d.path()), Err(vec![]));
        let rollout = d.path().join("rollout.jsonl");
        std::fs::write(&rollout, "{}").expect("write");
        std::fs::write(d.path().join(HOOK_PAYLOADS), "{}").expect("write");
        assert_eq!(transcript_in("codex", d.path()), Ok(rollout.clone()));
        std::fs::write(d.path().join("rollout-stale.jsonl"), "{}").expect("write");
        let stale = transcript_in("codex", d.path()).expect_err("two transcripts");
        assert_eq!(stale.len(), 2, "{stale:?}");
        assert!(stale.contains(&rollout));
    }

    #[test]
    fn a_run_dirs_driver_copy_is_never_capture_data() {
        let d = tempfile::tempdir().expect("run dir");
        std::fs::write(d.path().join(HOOK_PAYLOADS), "{}\n").expect("write");
        std::fs::create_dir_all(d.path().join(DRIVER_COPY).join("deep")).expect("mkdir");
        std::fs::write(d.path().join(DRIVER_COPY).join("x.jsonl"), "{}\n").expect("write");
        std::fs::write(d.path().join(DRIVER_COPY).join("deep/y.jsonl"), "{}\n").expect("write");
        std::fs::create_dir(d.path().join("s")).expect("mkdir");
        std::fs::write(d.path().join("s").join("t.jsonl"), "{}\n").expect("write");
        let names: Vec<_> = jsonl_files_under(d.path())
            .iter()
            .map(|p| p.strip_prefix(d.path()).expect("under").to_owned())
            .collect();
        assert_eq!(
            names,
            [PathBuf::from(HOOK_PAYLOADS), PathBuf::from("s/t.jsonl")]
        );
    }

    /// A link is none of a capture's files, even one to a file it lists.
    #[cfg(unix)]
    #[test]
    fn a_link_is_none_of_a_captures_files() {
        let d = tempfile::tempdir().expect("tempdir");
        let subagents = d.path().join("r/subagents");
        std::fs::create_dir_all(&subagents).expect("mkdir");
        let child = subagents.join("agent-a1.jsonl");
        std::fs::write(&child, "{}\n").expect("write");
        let meta = subagents.join("agent-a1.meta.json");
        std::os::unix::fs::symlink(&child, &meta).expect("link the meta file");
        let hooks = d.path().join(HOOK_PAYLOADS);
        std::os::unix::fs::symlink(&child, &hooks).expect("link the hooks");
        assert_eq!(capture_files_under("claude-code", d.path()), [child]);
    }

    #[cfg(unix)]
    #[test]
    fn only_regular_files_are_walked_and_a_link_is_not_followed() {
        let d = tempfile::tempdir().expect("dir");
        let outside = tempfile::tempdir().expect("outside");
        std::fs::write(outside.path().join("secret.log"), "s").expect("write");
        std::fs::write(d.path().join("a.log"), "a").expect("write");
        std::os::unix::fs::symlink(outside.path(), d.path().join("link-to-dir")).expect("link");
        std::os::unix::fs::symlink(outside.path().join("secret.log"), d.path().join("link.log"))
            .expect("link");
        std::os::unix::fs::symlink(d.path().join("nowhere"), d.path().join("broken"))
            .expect("link");
        let fifo = d.path().join("fifo");
        let made = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .expect("mkfifo");
        assert!(made.success());
        assert_eq!(files_under(d.path()), [d.path().join("a.log")]);
    }
}
