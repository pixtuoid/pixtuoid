//! What a decoder READS of a capture, derived by probe and never listed: a
//! subtree is unread when neutralizing it leaves everything the registry derives
//! from its file unchanged. The recorder strips captures with it, so a field a
//! decoder stopped reading cannot linger in committed bytes.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::provenance::{Deidentified, Provenance};
use super::{Capture, Drive, FileKind, LineFailure, WireLine, captures};
use crate::source::daemon::DecodedPresence;
use crate::source::registry;

/// One strip pass.
#[derive(Debug, Default)]
pub struct Strip {
    /// Subtrees blanked across every file, each non-empty unit that went
    /// counting as one, so [`Self::units_gone`] overlaps it.
    pub blanked: usize,
    /// Files left whole, each with its first parse error: half-rewriting one
    /// would corrupt the bytes. The committed-tree gate refuses to skip such a
    /// unit at all (`no_identity_key_holds_a_value`).
    pub not_json: Vec<(PathBuf, String)>,
    /// Each stripped file's blank leaves the decoders read once set, as
    /// `<unit>:<pointer>`: the view its record keeps.
    pub sentinel_reads: BTreeMap<PathBuf, BTreeSet<String>>,
    /// Each file's units that went, counted from 1 as they stood before the
    /// strip; a file that lost none is absent.
    pub(crate) gone: BTreeMap<PathBuf, BTreeSet<usize>>,
}

impl Strip {
    /// How many units went across every file.
    pub fn units_gone(&self) -> usize {
        self.gone.values().map(BTreeSet::len).sum()
    }
}

/// Blank every subtree no decoder reads but the stamps `kept_key` keeps, so an
/// operator's roster, instructions and paths leave without anyone naming them.
/// DERIVED, never listed — a subtree is blanked when blanking it leaves the
/// decoded events identical — because a hand-kept list drifts in the one
/// direction nothing catches: a field the decoder stopped reading stays in the
/// bytes. Top-down, so an unread container collapses whole, element count
/// included, and a transcript line no read needs goes, write stamp and all:
/// how many such lines a CLI writes moves run to run (Claude Code's, around a
/// tool call, across back-to-back hermetic records).
///
/// # Errors
///
/// If a file cannot be read or rewritten.
pub fn strip_unread(source: &str, files: &[PathBuf]) -> std::io::Result<Strip> {
    let mut strip = Strip::default();
    for file in files {
        let Some(drive) = Drive::for_file(source, file) else {
            continue;
        };
        let (raw, mut units) = match parsed_units(source, file)? {
            Ok(parsed) => parsed,
            Err(e) => {
                strip.not_json.push((file.clone(), e.to_string()));
                continue;
            }
        };
        let per_unit = strip_with(source, &drive, &mut units);
        strip
            .sentinel_reads
            .insert(file.clone(), sentinel_reads_of(source, &drive, &mut units));
        let (mut out, mut gone) = (String::new(), BTreeSet::new());
        for (i, here) in per_unit.into_iter().enumerate() {
            strip.blanked += here;
            if is_gone(&units[i]) {
                gone.insert(i + 1);
                continue;
            }
            if here == 0 {
                out.push_str(&raw[i]);
            } else {
                out.push_str(&serde_json::to_string(&units[i])?);
            }
            if drive.kind() != FileKind::MetaFile {
                out.push('\n');
            }
        }
        if !gone.is_empty() {
            strip.gone.insert(file.clone(), gone);
        }
        replace_atomically(file, out.as_bytes())?;
    }
    Ok(strip)
}

/// Whether `unit` went, which the strip holds as `null` so each unit stays
/// beside its raw one.
fn is_gone(unit: &Value) -> bool {
    unit.is_null()
}

/// `read`, a `<unit>:<pointer>`, on the unit it moves to once the `gone` units
/// above it go; `None` when its own unit went.
fn moved_past(read: &str, gone: &BTreeSet<usize>) -> Option<String> {
    let (unit, at) = read.split_once(':')?;
    let unit: usize = unit.parse().ok()?;
    (!gone.contains(&unit)).then(|| format!("{}:{at}", unit - gone.range(..unit).count()))
}

/// `file`'s `units` ([`wire_units`](super::wire_units)) blanked as
/// [`strip_unread`] blanks them, a unit that goes left `null`; `false` only for
/// a transcript of a source with no line decoder, which a strip leaves as it is.
pub(crate) fn strip_units(source: &str, file: &Path, units: &mut [Value]) -> bool {
    let Some(drive) = Drive::for_file(source, file) else {
        return false;
    };
    strip_with(source, &drive, units);
    true
}

/// Each unit's count of subtrees blanked, `units` rewritten in place.
fn strip_with(source: &str, drive: &Drive, units: &mut [Value]) -> Vec<usize> {
    let base = events_of(source, drive, units);
    (0..units.len())
        .map(|i| probe(source, drive, units, &base, i, ""))
        .collect()
}

/// What a leaf [`blank_of`] could have blanked holds while the decoders are
/// asked whether they read it, a value of its own type; `None` for any other
/// leaf. A string's is path-shaped and under
/// [`SUBAGENTS_DIR`](crate::source::decoder::SUBAGENTS_DIR), so a decoder that
/// parses a nested transcript's parent out of one reads it.
fn sentinel_for(leaf: &Value) -> Option<Value> {
    match leaf {
        Value::String(s) if s.is_empty() => Some(Value::String(format!(
            "/pixtuoid-sentinel/{}/pixtuoid-sentinel.jsonl",
            crate::source::decoder::SUBAGENTS_DIR
        ))),
        Value::Number(n) if n.as_f64() == Some(0.0) => Some(Value::from(1)),
        Value::Bool(false) => Some(Value::Bool(true)),
        _ => None,
    }
}

/// Each blank leaf under `at` in `v`, by pointer, a [`kept_key`] aside.
fn blank_leaves(source: &str, kind: FileKind, v: &Value, at: &str, out: &mut Vec<String>) {
    match v {
        Value::Object(m) => m
            .iter()
            .filter(|(k, _)| !kept_key(source, kind, at, k))
            .for_each(|(k, x)| blank_leaves(source, kind, x, &child_pointer(at, k), out)),
        Value::Array(a) => a
            .iter()
            .enumerate()
            .for_each(|(k, x)| blank_leaves(source, kind, x, &format!("{at}/{k}"), out)),
        leaf if sentinel_for(leaf).is_some() => out.push(at.to_owned()),
        _ => {}
    }
}

/// Each blank leaf of `units` that changes what the registry derives once it
/// holds its [`sentinel_for`], as `<unit>:<pointer>`, the unit counted from 1
/// among those the strip writes: a field the decoders read that the bytes hold
/// no value for. Whether the strip blanked it or the wire sent it blank, the
/// bytes cannot say, so a capture's record keeps the set its strip saw, and one
/// a decoder reads LATER is a field that decoder never saw a value of
/// (`a_committed_scenario_strips_to_its_events_and_bytes_and_blanked_no_field_a_decoder_reads`).
fn sentinel_reads_of(source: &str, drive: &Drive, units: &mut [Value]) -> BTreeSet<String> {
    let base = events_of(source, drive, units);
    let mut read = BTreeSet::new();
    let written: Vec<usize> = (0..units.len()).filter(|&i| !is_gone(&units[i])).collect();
    for (n, &i) in written.iter().enumerate() {
        let mut blanks = Vec::new();
        blank_leaves(source, drive.kind(), &units[i], "", &mut blanks);
        for at in blanks {
            let Some(slot) = units[i].pointer_mut(&at) else {
                continue;
            };
            let Some(sentinel) = sentinel_for(slot) else {
                continue;
            };
            let blank = std::mem::replace(slot, sentinel);
            if events_of(source, drive, units) != base {
                read.insert(format!("{}:{at}", n + 1));
            }
            if let Some(slot) = units[i].pointer_mut(&at) {
                *slot = blank;
            }
        }
    }
    read
}

/// Write `bytes` over `file` through a sibling and a rename, so a reader never
/// sees a half-written capture. Std rather than `tempfile`, which
/// `deny-arch.toml`'s allowlist does not carry (architecture invariant #1). The
/// sibling keeps the original's permissions and is removed if any step fails.
fn replace_atomically(file: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = sibling_of(file);
    let written = (|| {
        let mut f = std::fs::File::create_new(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        std::fs::set_permissions(&tmp, std::fs::metadata(file)?.permissions())?;
        std::fs::rename(&tmp, file)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

/// A name beside `file`, unique per process and call: two strips of one file
/// never share a sibling.
fn sibling_of(file: &Path) -> PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut name = file.as_os_str().to_owned();
    name.push(format!(".{}-{n}.tmp", std::process::id()));
    PathBuf::from(name)
}

/// Strip every capture under `root` in place — local and unbilled — and
/// record the count in its provenance.
/// `blanked` counts every subtree blanked from the original recording: a pass
/// adds to the record's count, and one that blanks nothing leaves it alone.
/// `report` hears each capture as soon as its rewrite lands, so a later failure
/// cannot hide one that already happened.
///
/// # Errors
///
/// If a provenance or capture file cannot be read, parsed or rewritten.
pub fn strip_corpus(root: &Path, mut report: impl FnMut(&Capture, &Strip)) -> std::io::Result<()> {
    for capture in captures(root) {
        let path = capture.provenance_path();
        let mut record = Provenance::read(&path)?;
        let Provenance::Recorded(r) = &mut record;
        let files = capture.files();
        if files.is_empty() {
            continue;
        }
        let strip = strip_unread(&capture.source, &files)?;
        let mut changed = false;
        if strip.blanked > 0 {
            let Deidentified::Stripped { blanked } = r.deidentified;
            r.deidentified = Deidentified::Stripped {
                blanked: blanked + strip.blanked,
            };
            changed = true;
        }
        // Shrink only: a read the record lacks is one a decoder grew after the
        // capture was stripped, which only a re-recording may add.
        for (file, now) in &strip.sentinel_reads {
            let key = super::slashed_under(&capture.dir, file)?;
            let gone = strip.gone.get(file).cloned().unwrap_or_default();
            if let Some(kept) = r.sentinel_reads.get_mut(&key) {
                let moved: BTreeSet<String> = (kept.iter())
                    .filter_map(|read| moved_past(read, &gone))
                    .filter(|read| now.contains(read))
                    .collect();
                changed |= moved != *kept;
                *kept = moved;
            }
        }
        let named = files
            .iter()
            .map(|f| super::slashed_under(&capture.dir, f))
            .collect::<std::io::Result<BTreeSet<_>>>()?;
        let before = r.sentinel_reads.len();
        r.sentinel_reads
            .retain(|file, reads| !reads.is_empty() && named.contains(file));
        changed |= r.sentinel_reads.len() != before;
        if changed {
            record.write_to(&path)?;
        }
        report(&capture, &strip);
    }
    Ok(())
}

/// A hook-payloads file, by the name the recorder gives it, `.new` included.
pub(crate) fn is_hook_payloads(file: &Path) -> bool {
    file.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with(crate::harness::HOOK_PAYLOADS))
}

type Parsed = (Vec<String>, Vec<Value>);

fn parsed_units(source: &str, file: &Path) -> std::io::Result<Result<Parsed, serde_json::Error>> {
    let text = std::fs::read_to_string(file)?;
    let mut raw = Vec::new();
    let mut units = Vec::new();
    for unit in captures::wire_units(source, file, &text) {
        match serde_json::from_str(unit) {
            Ok(v) => {
                raw.push(unit.to_string());
                units.push(v);
            }
            Err(e) => return Ok(Err(e)),
        }
    }
    Ok(Ok((raw, units)))
}

type Decoded = (
    Vec<String>,
    Vec<String>,
    Vec<String>,
    Vec<DecodedPresence>,
    Vec<String>,
);

/// Everything the registry reads from a unit, not only the line decoder: a
/// daemon's payloads decode to no `AgentEvent` by design (presence rides
/// `presence_decoder`), and the watcher registers a `transcript` through
/// `cwd_extractor` and `parent_extractor` on whichever line a first sight
/// reads, a revived file's new bytes included. A hook payload never meets them.
/// Compared as rendered, the way a golden is: `PathBuf` equality drops a
/// trailing slash, and grok's `workspaceRoot` fallback differs by exactly that.
/// Over the units the strip writes, a unit's own reads listed only where it has
/// any: a unit that derives nothing reads the same there or gone.
fn events_of(source: &str, drive: &Drive, units: &[Value]) -> Decoded {
    let transcript = drive.kind() == FileKind::Session;
    let units: Vec<&Value> = units.iter().filter(|u| !is_gone(u)).collect();
    let d = drive.lines(units.iter().map(|u| WireLine::unchecked(u.to_string())));
    let parent = registry::parent_extractor_for(source);
    let mut first_sight: Vec<String> = units
        .iter()
        .filter(|_| transcript)
        .filter_map(|&u| {
            let (cwd, up) = (
                registry::cwd_extractor_for(source)(u),
                parent.and_then(|f| f(u)),
            );
            (cwd.is_some() || up.is_some()).then(|| format!("{cwd:?} {up:?}"))
        })
        .collect();
    // Whether the watcher admits the file at all is a first-sight read too.
    if let Some(filter) = registry::head_filter_for(source).filter(|_| transcript) {
        let head: String = units.iter().map(|u| format!("{u}\n")).collect();
        first_sight.push(format!("{:?}", filter(head.as_bytes())));
    }
    // A first sight can read the first line alone, before the next lands, and
    // registers its session from that line's own cwd and parent.
    if let Some(&first) = units.first().filter(|_| transcript) {
        first_sight.push(format!(
            "{:?} {:?} {:?}",
            drive.lines([WireLine::unchecked(first.to_string())]).events,
            registry::cwd_extractor_for(source)(first),
            parent.and_then(|f| f(first))
        ));
    }
    let presence = units
        .iter()
        .filter_map(|u| registry::presence_of(u.as_object()?)?.1.ok())
        .collect();
    let failures = |f: &[LineFailure]| f.iter().map(|x| format!("{x:?}")).collect::<Vec<_>>();
    (
        d.events.iter().map(|e| format!("{e:?}")).collect(),
        failures(&d.decode_errors),
        d.breadcrumbs,
        presence,
        first_sight,
    )
}

/// What blanking writes over `node`, its type's empty value; `None` when that
/// would leave it as it is (a null, or a value already empty).
pub(crate) fn blank_of(node: &Value) -> Option<Value> {
    let blank = match node {
        Value::Null => return None,
        Value::Bool(_) => Value::Bool(false),
        Value::Number(_) => Value::from(0),
        Value::String(_) => Value::String(String::new()),
        Value::Array(_) => Value::Array(Vec::new()),
        Value::Object(_) => Value::Object(serde_json::Map::new()),
    };
    (blank != *node).then_some(blank)
}

/// What [`probe`] writes over `node`: [`blank_of`], but a hook payload's root
/// keeps its shim stamps, since without its source stamp a line is no source's
/// and decodes to nothing, read or not.
fn neutral_of(kind: FileKind, at: &str, node: &Value) -> Option<Value> {
    match node {
        Value::Object(m) if kind == FileKind::Hooks && at.is_empty() => {
            let stamps: serde_json::Map<String, Value> = m
                .iter()
                .filter(|(k, _)| is_shim_stamp(at, k))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            (stamps.len() != m.len()).then_some(Value::Object(stamps))
        }
        _ => blank_of(node),
    }
}

/// The JSON pointer to `key` under `at`, escaped
/// (<https://www.rfc-editor.org/rfc/rfc6901.html#section-3>).
pub(crate) fn child_pointer(at: &str, key: &str) -> String {
    format!("{at}/{}", key.replace('~', "~0").replace('/', "~1"))
}

/// Whether `key` under `at` is one of a hook payload's top-level
/// [`SHIM_STAMPS`](crate::source::decoder::SHIM_STAMPS), which the strip keeps:
/// [`FORWARDED_AT_STAMP`](crate::source::decoder::FORWARDED_AT_STAMP) is read by no decoder,
/// but the merge orders lines by it.
pub(crate) fn is_shim_stamp(at: &str, key: &str) -> bool {
    at.is_empty() && crate::source::decoder::SHIM_STAMPS.contains(&key)
}

/// How a transcript line spells the instant its CLI wrote it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Spelling {
    /// An RFC 3339 string.
    Rfc3339,
    /// An RFC 3339 string to the whole second, cut or rounded, so the write is
    /// within a second either side of it.
    Rfc3339Secs,
    /// An integer count of microseconds since the epoch.
    EpochMicros,
}

impl Spelling {
    /// The JSON value it writes, the instant in group 1, which a recording's
    /// canonical form masks ([`canonical_capture`](super::canonical_capture)).
    pub(crate) fn value_pattern(self) -> &'static str {
        match self {
            Self::Rfc3339 | Self::Rfc3339Secs => r#""(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d+)?Z)""#,
            Self::EpochMicros => r"([1-9]\d*)",
        }
    }
}

/// A transcript's write stamp, which the merge orders a two-transport source's
/// transcript by and the corpus dates a capture by
/// ([`write_windows`](super::merge::write_windows)): the top-level key it
/// rides, and its spelling.
pub(crate) const WRITE_STAMPS: &[(&str, &str, Spelling)] = &[
    // Its recorded stamps carry no fraction
    // (`antigravity/fixtures/*/*/.system_generated/logs/transcript.jsonl`).
    ("antigravity", "created_at", Spelling::Rfc3339Secs),
    ("claude-code", "timestamp", Spelling::Rfc3339),
    ("codex", "timestamp", Spelling::Rfc3339),
    ("copilot", "timestamp", Spelling::Rfc3339),
    // Not its `timestamp`, to the whole second (`grok::decode_grok_line`'s
    // line shape), which lets a line reach the reducer ahead of a hook grok
    // fired before writing it.
    ("grok", "timestamp_us", Spelling::EpochMicros),
    ("omp", "timestamp", Spelling::Rfc3339),
];

/// Whether `key` under `at` is a transcript's or records file's write stamp,
/// which the strip keeps whether or not a decoder reads it, but on a line that
/// goes or blanks whole: the merge test (`tests/sources/merge.rs`) orders a
/// session's two streams by it, and the corpus rule
/// [`calls_after_child_end`](super::merge::calls_after_child_end) a run's every
/// file.
fn is_write_stamp(source: &str, kind: FileKind, at: &str, key: &str) -> bool {
    matches!(kind, FileKind::Session | FileKind::Records)
        && at.is_empty()
        && WRITE_STAMPS
            .iter()
            .any(|&(s, k, _)| s == source && k == key)
}

/// Whether `key` under `at` is one the strip keeps whatever the decoders read:
/// a hook payload's shim stamp, or a transcript's or records file's write stamp.
fn kept_key(source: &str, kind: FileKind, at: &str, key: &str) -> bool {
    (kind == FileKind::Hooks && is_shim_stamp(at, key)) || is_write_stamp(source, kind, at, key)
}

/// Each non-empty string leaf of `v` under `at`, as `(pointer, value)`, a
/// string that holds JSON read on under its own pointer.
pub(crate) fn string_leaves(v: &Value, at: &str, out: &mut BTreeSet<(String, String)>) {
    match v {
        Value::Object(m) => {
            for (k, x) in m {
                string_leaves(x, &child_pointer(at, k), out);
            }
        }
        Value::Array(a) => {
            for x in a {
                string_leaves(x, &format!("{at}/*"), out);
            }
        }
        Value::String(s) if !s.is_empty() => {
            if let Some(inner) = embedded_json(s) {
                string_leaves(&inner, at, out);
            }
            out.insert((at.to_owned(), s.clone()));
        }
        _ => {}
    }
}

/// The JSON a string holds, which the censuses read on into: codex's
/// `arguments` keys its call's fields.
pub(crate) fn embedded_json(s: &str) -> Option<Value> {
    s.starts_with(['{', '['])
        .then(|| serde_json::from_str(s).ok())
        .flatten()
}

fn probe(
    source: &str,
    drive: &Drive,
    units: &mut [Value],
    base: &Decoded,
    i: usize,
    at: &str,
) -> usize {
    let kind = drive.kind();
    // A line of a transcript or of records goes whole; a hook payload, or a
    // meta file's one value, keeps its frame.
    if at.is_empty() && matches!(kind, FileKind::Session | FileKind::Records) {
        let unit = std::mem::replace(&mut units[i], Value::Null);
        if events_of(source, drive, units) == *base {
            return usize::from(blank_of(&unit).is_some());
        }
        units[i] = unit;
    }
    let slot = units[i]
        .pointer_mut(at)
        .expect("`at` is a pointer into the unit's own value");
    let Some(neutral) = neutral_of(kind, at, slot) else {
        return 0;
    };
    let kept = std::mem::replace(slot, neutral);
    if events_of(source, drive, units) == *base {
        return 1;
    }
    if let Value::String(text) = &kept
        && text.contains('\n')
    {
        return probe_text_lines(source, drive, units, base, (i, at), text);
    }
    let children: Vec<String> = match &kept {
        Value::Array(a) => (0..a.len()).map(|k| format!("{at}/{k}")).collect(),
        Value::Object(m) => m
            .keys()
            .filter(|k| !kept_key(source, kind, at, k))
            .map(|k| child_pointer(at, k))
            .collect(),
        _ => Vec::new(),
    };
    *units[i]
        .pointer_mut(at)
        .expect("`at` is a pointer into the unit's own value") = kept;
    children
        .iter()
        .map(|child| probe(source, drive, units, base, i, child))
        .sum()
}

/// A read string's text lines are its subtrees: each goes that leaves what the
/// registry derives as it was, so a report or a path riding beside the read
/// part leaves too. Returns how many text lines went.
fn probe_text_lines(
    source: &str,
    drive: &Drive,
    units: &mut [Value],
    base: &Decoded,
    (i, at): (usize, &str),
    text: &str,
) -> usize {
    let mut kept: Vec<&str> = text.split('\n').collect();
    let mut went = 0;
    let set = |units: &mut [Value], parts: &[&str]| {
        *units[i]
            .pointer_mut(at)
            .expect("`at` is a pointer into the unit's own value") = parts.join("\n").into();
    };
    let mut k = 0;
    while k < kept.len() {
        let mut fewer = kept.clone();
        fewer.remove(k);
        set(units, &fewer);
        if events_of(source, drive, units) == *base {
            kept = fewer;
            went += 1;
        } else {
            k += 1;
        }
    }
    set(units, &kept);
    went
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use crate::harness::HOOK_PAYLOADS;
    use crate::harness::sources_root;

    /// The strip reads a meta file split over lines as its one value, and
    /// writes it back stripped.
    #[test]
    fn a_meta_file_split_over_lines_is_stripped_as_its_one_value() {
        let d = tempfile::tempdir().expect("tempdir");
        let meta = d.path().join("r/subagents/agent-a1.meta.json");
        std::fs::create_dir_all(meta.parent().expect("a parent")).expect("mkdir");
        let value = serde_json::json!({"agentType": "general-purpose",
            "requestShape": "foreground", "toolUseId": "toolu_a"});
        std::fs::write(&meta, serde_json::to_string_pretty(&value).expect("json")).expect("write");
        let strip = strip_unread("claude-code", std::slice::from_ref(&meta)).expect("strip");
        assert!(strip.not_json.is_empty(), "{:?}", strip.not_json);
        let kept: Value =
            serde_json::from_str(&std::fs::read_to_string(&meta).expect("read")).expect("json");
        assert_eq!(kept["agentType"], "", "no decoder reads it");
        assert_eq!(kept["toolUseId"], "toolu_a");
    }

    /// The recorder's `.new` copy of a meta file or a journal is stripped as
    /// the file it replaces, so it keeps what the decoders read there.
    #[test]
    fn a_new_copy_is_stripped_as_the_file_it_replaces() {
        let d = tempfile::tempdir().expect("tempdir");
        let meta = d.path().join("r/subagents/agent-a1.meta.json.new");
        let journal = d
            .path()
            .join("r/subagents/workflows/wf_1/journal.jsonl.new");
        for (file, value) in [
            (
                &meta,
                serde_json::json!({"requestShape": "foreground", "toolUseId": "toolu_a"}),
            ),
            (
                &journal,
                serde_json::json!({"type": "result", "agentId": "a1"}),
            ),
        ] {
            std::fs::create_dir_all(file.parent().expect("a parent")).expect("mkdir");
            std::fs::write(file, value.to_string()).expect("write");
        }
        strip_unread("claude-code", &[meta.clone(), journal.clone()]).expect("strip");
        let read = |file: &Path| -> Value {
            serde_json::from_str(&std::fs::read_to_string(file).expect("read")).expect("json")
        };
        assert_eq!(read(&meta)["toolUseId"], "toolu_a");
        assert_eq!(read(&journal)["agentId"], "a1");
    }

    #[test]
    fn a_child_pointer_escapes_tilde_before_slash() {
        assert_eq!(child_pointer("/a", "b"), "/a/b");
        assert_eq!(child_pointer("", "x~y/z"), "/x~0y~1z");
        assert_eq!(
            child_pointer("", "~1"),
            "/~01",
            "a literal ~1 stays a tilde and a 1"
        );
    }

    fn scenario_events(source: &str, files: &[PathBuf]) -> Vec<Decoded> {
        files
            .iter()
            .filter_map(|f| {
                let (_, units) = parsed_units(source, f).ok()?.ok()?;
                Some(events_of(source, &Drive::for_file(source, f)?, &units))
            })
            .collect()
    }

    fn first_key(line: &str) -> &str {
        line.trim_start_matches('{')
            .split('"')
            .nth(1)
            .expect("an object with a key")
    }

    /// Plant a key no decoder reads on the first non-empty line, so the test
    /// holds whether or not the committed corpus has already been stripped.
    fn plant_unread(file: &Path, key: &str, value: &str) {
        let text = std::fs::read_to_string(file).expect("read");
        let mut planted = false;
        let out: Vec<String> = text
            .lines()
            .map(|l| {
                let mut v: serde_json::Value = serde_json::from_str(l).expect("json");
                if !planted && v.as_object().is_some_and(|o| !o.is_empty()) {
                    v[key] = serde_json::Value::String(value.into());
                    planted = true;
                }
                serde_json::to_string(&v).expect("json")
            })
            .collect();
        assert!(planted, "no non-empty line to plant on");
        std::fs::write(file, out.join("\n") + "\n").expect("write");
    }

    fn transcript_in(source: &str, scenario: &Path) -> PathBuf {
        crate::harness::transcript_in(source, scenario).unwrap_or_else(|found| {
            panic!(
                "{}: one transcript per scenario, found {found:?}",
                scenario.display()
            )
        })
    }

    fn stripped_copy_of(src: &Path) -> (tempfile::TempDir, PathBuf) {
        let d = tempfile::tempdir().expect("tempdir");
        let to = d.path().join(src.file_name().expect("file name"));
        std::fs::copy(src, &to).expect("copy");
        (d, to)
    }

    fn stripped_copy(source: &str, scenario: &str, name: &str) -> (tempfile::TempDir, PathBuf) {
        stripped_copy_of(
            &crate::harness::fixtures_dir(&crate::harness::sources_root(), source)
                .join(scenario)
                .join(name),
        )
    }

    /// A code-mode cell's source is read for its first `tools.` call alone
    /// (`codex::cell_tool`), so a text line beside that call leaves the read
    /// string as an unread field leaves its line.
    #[test]
    fn a_read_string_keeps_only_the_text_lines_a_decoder_reads() {
        const PLANTED: &str = "// planted: a text line no decoder reads";
        let src = sources_root().join("codex/fixtures/code-mode-failure-hermetic");
        let (_d, rollout) = stripped_copy_of(&transcript_in("codex", &src));
        let (_, mut lines) = parsed_units("codex", &rollout)
            .expect("read")
            .expect("json");
        let cell = |l: &Value| l["payload"]["input"].as_str().map(str::to_owned);
        let at = (lines.iter())
            .position(|l| cell(l).is_some_and(|s| s.contains("tools.")))
            .expect("a cell calling a tool");
        let planted = format!("{PLANTED}\n{}", cell(&lines[at]).expect("its source"));
        lines[at]["payload"]["input"] = planted.into();
        let text: Vec<String> = lines.iter().map(Value::to_string).collect();
        std::fs::write(&rollout, text.join("\n") + "\n").expect("write");
        let files = vec![rollout.clone()];
        let before = scenario_events("codex", &files);

        strip_unread("codex", &files).expect("strip");

        assert_eq!(scenario_events("codex", &files), before);
        let (_, mut stripped) = parsed_units("codex", &rollout)
            .expect("read")
            .expect("json");
        let kept = cell(&stripped[at]).expect("a read string stays");
        assert!(
            !kept.contains(PLANTED),
            "an unread text line stayed: {kept:?}"
        );
        let drive = Drive::for_file("codex", &rollout).expect("a transcript");
        let base = events_of("codex", &drive, &stripped);
        let kept: Vec<&str> = kept.split('\n').collect();
        assert!(
            kept.len() > 1 || !kept[0].is_empty(),
            "the read text line went"
        );
        for k in 0..kept.len() {
            let mut fewer = kept.clone();
            fewer.remove(k);
            stripped[at]["payload"]["input"] = fewer.join("\n").into();
            assert_ne!(
                events_of("codex", &drive, &stripped),
                base,
                "text line {k} ({:?}) stayed, yet no decoder reads it",
                kept[k]
            );
        }
    }

    #[test]
    fn a_daemon_capture_keeps_what_its_presence_decoder_reads() {
        let (_d, hooks) = stripped_copy("openclaw", "tool-run-hermetic", HOOK_PAYLOADS);
        let files = vec![hooks.clone()];
        let before = scenario_events("openclaw", &files);
        let wire = std::fs::read_to_string(&hooks).expect("read");
        strip_unread("openclaw", &files).expect("strip");
        assert_eq!(scenario_events("openclaw", &files), before);
        let stripped = std::fs::read_to_string(&hooks).expect("read");
        assert_eq!(
            stripped.lines().next(),
            wire.lines().next(),
            "every field of `gateway_start` is read or a shim stamp, so the line is untouched"
        );
    }

    /// `PathBuf` equality drops the trailing slash a rendered event keeps, so a
    /// probe comparing paths would blank `cwd` here, its fallback naming the
    /// same directory with a slash. No current CLI's wire has the shape (grok's
    /// before 1.0.70 did), so the line is written here.
    #[test]
    fn a_cwd_whose_fallback_differs_by_a_trailing_slash_survives_the_strip() {
        let d = tempfile::tempdir().expect("tempdir");
        let hooks = d.path().join(crate::harness::HOOK_PAYLOADS);
        std::fs::write(
            &hooks,
            r#"{"hookEventName":"session_start","sessionId":"s1","cwd":"/private/tmp/pixtuoid-capture/proj","workspaceRoot":"/private/tmp/pixtuoid-capture/proj/","_pixtuoid_source":"grok"}"#,
        )
        .expect("write");
        let rendered = |p: &Path| -> Vec<String> {
            let text = std::fs::read_to_string(p).expect("read");
            Drive::hooks()
                .lines(text.lines().map(|l| WireLine::unchecked(l.to_owned())))
                .events
                .iter()
                .map(|e| format!("{e:?}"))
                .collect()
        };
        let before = rendered(&hooks);
        assert!(before.iter().any(|e| e.contains("pixtuoid-capture/proj\"")));
        strip_unread("grok", std::slice::from_ref(&hooks)).expect("strip");
        assert_eq!(rendered(&hooks), before);
    }

    #[test]
    fn the_first_sight_cwd_survives_the_strip() {
        let (_d, rollout) = stripped_copy_of(&transcript_in(
            "codex",
            &sources_root().join("codex/fixtures/tool-run-hermetic"),
        ));
        let cwds = |p: &Path| -> Vec<Option<PathBuf>> {
            let extract = registry::cwd_extractor_for("codex");
            parsed_units("codex", p)
                .expect("read")
                .expect("json")
                .1
                .iter()
                .map(extract)
                .collect()
        };
        let before = cwds(&rollout);
        assert!(
            before
                .iter()
                .any(|c| c.as_ref().is_some_and(|p| !p.as_os_str().is_empty())),
            "the rollout carries the cwd first-sight registers"
        );
        strip_unread("codex", std::slice::from_ref(&rollout)).expect("strip");
        assert_eq!(cwds(&rollout), before);
    }

    /// First-sight registers a transcript, never a hook payload, so a hook
    /// line's cwd survives only where a decoder reads it: hermes's finalize,
    /// outside any turn, reads none, and its every in-turn event reads its own.
    #[test]
    fn a_hook_lines_cwd_is_unread_unless_a_decoder_reads_it() {
        const CWD: &str = "/planted/proj";
        let (_d, hooks) = stripped_copy("hermes", "permission-hermetic", HOOK_PAYLOADS);
        let (_, mut lines) = parsed_units("hermes", &hooks).expect("read").expect("json");
        for line in &mut lines {
            line["cwd"] = CWD.into();
        }
        let text: Vec<String> = lines.iter().map(Value::to_string).collect();
        std::fs::write(&hooks, text.join("\n") + "\n").expect("write");

        strip_unread("hermes", std::slice::from_ref(&hooks)).expect("strip");

        let (_, stripped) = parsed_units("hermes", &hooks).expect("read").expect("json");
        let outside = crate::source::hermes::OUTSIDE_A_TURN;
        for line in &stripped {
            let event = line["hook_event_name"].as_str().expect("an event");
            let want = if outside.contains(&event) { "" } else { CWD };
            assert_eq!(line["cwd"], want, "{event}");
        }
        assert!(
            stripped
                .iter()
                .any(|l| outside.contains(&l["hook_event_name"].as_str().unwrap_or_default())),
            "the capture holds an event outside a turn"
        );
    }

    #[test]
    fn the_shim_stamps_survive_the_strip() {
        for (source, scenario) in [
            ("claude-code", "tool-run-hermetic"),
            ("grok", "model-error-hermetic"), // its agent_error line decodes to nothing
        ] {
            let (_d, hooks) = stripped_copy(source, scenario, HOOK_PAYLOADS);
            let stamps = |p: &Path| -> Vec<_> {
                parsed_units(source, p)
                    .expect("read")
                    .expect("json")
                    .1
                    .iter()
                    .map(|l| crate::source::decoder::SHIM_STAMPS.map(|key| l[key].clone()))
                    .collect()
            };
            let before = stamps(&hooks);
            assert!(
                before
                    .iter()
                    .all(|[at, ..]| at.as_i64().is_some_and(|ms| ms > 0))
            );
            assert!(before.iter().flatten().all(|v| !v.is_null()));
            strip_unread(source, std::slice::from_ref(&hooks)).expect("strip");
            assert_eq!(stamps(&hooks), before, "{source}/{scenario}");
        }
    }

    #[test]
    fn a_transcripts_write_stamp_survives_the_strip_where_its_line_does() {
        const STAMP: &str = "2026-10-27T04:47:02.517Z";
        let (_d, rollout) = stripped_copy_of(&transcript_in(
            "codex",
            &sources_root().join("codex/fixtures/tool-run-hermetic"),
        ));
        let (_e, hooks) = stripped_copy("codex", "tool-run-hermetic", HOOK_PAYLOADS);
        for file in [&rollout, &hooks] {
            let (_, mut lines) = parsed_units("codex", file).expect("read").expect("json");
            for line in &mut lines {
                if let Some(o) = line.as_object_mut().filter(|o| !o.is_empty()) {
                    o.insert("timestamp".into(), STAMP.into());
                }
            }
            let text: Vec<String> = lines.iter().map(Value::to_string).collect();
            std::fs::write(file, text.join("\n") + "\n").expect("write");
        }
        strip_unread("codex", &[rollout.clone(), hooks.clone()]).expect("strip");
        let (_, rollout) = parsed_units("codex", &rollout)
            .expect("read")
            .expect("json");
        let kept: Vec<&Value> = rollout
            .iter()
            .filter(|l| l.as_object().is_some_and(|o| !o.is_empty()))
            .collect();
        assert!(!kept.is_empty(), "a read line survives");
        for line in kept {
            assert_eq!(line["timestamp"], STAMP, "{line}");
        }
        let (_, hooks) = parsed_units("codex", &hooks).expect("read").expect("json");
        for line in &hooks {
            assert_eq!(
                line["timestamp"], "",
                "a hook's own stamp is no transcript's write stamp: {line}"
            );
        }
    }

    #[test]
    fn stripping_blanks_what_no_decoder_reads_and_changes_no_event() {
        let d = tempfile::tempdir().expect("tempdir");
        let src = sources_root().join("codex/fixtures/tool-run-hermetic");
        let files: Vec<PathBuf> = [transcript_in("codex", &src), src.join(HOOK_PAYLOADS)]
            .iter()
            .map(|from| {
                let to = d.path().join(from.file_name().expect("file name"));
                std::fs::copy(from, &to).expect("copy");
                to
            })
            .collect();

        plant_unread(&files[0], "installed_skills", "example-skill-1");
        let before = scenario_events("codex", &files);
        let wire = std::fs::read_to_string(&files[0]).expect("read");
        let model = wire
            .lines()
            .find_map(|l| {
                let v: Value = serde_json::from_str(l).ok()?;
                v["payload"]["model"].as_str().map(str::to_owned)
            })
            .filter(|m| !m.is_empty())
            .expect("a turn's model");
        let session_id = first_hook_field(&files[1], "session_id");
        let blanked = strip_unread("codex", &files).expect("strip").blanked;
        assert!(blanked > 0, "the planted key is unread");
        assert_eq!(scenario_events("codex", &files), before);

        let transcript = std::fs::read_to_string(&files[0]).expect("read");
        let rewritten = wire
            .lines()
            .zip(transcript.lines())
            .find(|(w, t)| w != t && *t != "{}")
            .expect("a line rewritten but not collapsed");
        assert_eq!(
            first_key(rewritten.1),
            first_key(rewritten.0),
            "a rewritten line keeps the wire's key order"
        );
        assert!(
            !transcript.contains("example-skill"),
            "a roster rides a field no decoder reads, so it leaves"
        );
        assert!(
            transcript.contains(&model),
            "the model is read, so it stays"
        );
        let hooks = std::fs::read_to_string(&files[1]).expect("read");
        assert!(
            hooks.contains(&session_id),
            "the hook's session_id keys coalescing, so it stays"
        );
    }

    /// A line of a type codex's decoders drop (its committed `dropped`).
    const UNREAD_LINE: &str =
        r#"{"timestamp":"2026-11-25T18:54:38.500Z","type":"world_state","payload":{"skills":[]}}"#;

    /// `file` with [`UNREAD_LINE`] after its first line.
    fn plant_unread_line(file: &Path) {
        let text = std::fs::read_to_string(file).expect("read");
        let (head, rest) = text.split_once('\n').expect("a first line");
        std::fs::write(file, format!("{head}\n{UNREAD_LINE}\n{rest}")).expect("write");
    }

    #[test]
    fn a_line_no_read_needs_leaves_no_trace() {
        let src = transcript_in(
            "codex",
            &sources_root().join("codex/fixtures/tool-run-hermetic"),
        );
        let stripped = |planted: usize| {
            let (d, rollout) = stripped_copy_of(&src);
            for _ in 0..planted {
                plant_unread_line(&rollout);
            }
            let strip = strip_unread("codex", std::slice::from_ref(&rollout)).expect("strip");
            let gone = strip.units_gone();
            let reads: Vec<_> = strip.sentinel_reads.into_values().collect();
            (
                std::fs::read_to_string(&rollout).expect("read"),
                reads,
                gone,
                d,
            )
        };
        let (bytes, reads, gone, _d) = stripped(0);
        assert!(
            reads.iter().any(|r| !r.is_empty()),
            "a read below the planted lines"
        );
        assert_eq!(gone, 0, "a stripped copy has no line left to go");
        let (planted, planted_reads, planted_gone, _p) = stripped(2);
        assert_eq!(planted, bytes);
        assert_eq!(planted_reads, reads);
        assert_eq!(planted_gone, 2, "lines, not the files they went from");
    }

    #[test]
    fn an_unread_line_ahead_of_a_cwd_stays_blanked_whole() {
        const UNREAD: &str = r#"{"type":"queue-operation","operation":"enqueue","timestamp":"2026-11-25T18:50:49.400Z"}"#;
        let src = transcript_in(
            "claude-code",
            &sources_root().join("claude_code/fixtures/tool-run-hermetic"),
        );
        let (_d, transcript) = stripped_copy_of(&src);
        let committed = std::fs::read_to_string(&transcript).expect("read");
        let from_cwd: String = (committed.lines())
            .skip_while(|l| l.trim() == "{}")
            .map(|l| format!("{l}\n"))
            .collect();
        let first: Value =
            serde_json::from_str(from_cwd.lines().next().expect("a line")).expect("json");
        assert!(
            registry::cwd_extractor_for("claude-code")(&first).is_some(),
            "its first read line carries a cwd"
        );
        std::fs::write(&transcript, format!("{UNREAD}\n{from_cwd}")).expect("write");

        strip_unread("claude-code", std::slice::from_ref(&transcript)).expect("strip");

        assert_eq!(
            std::fs::read_to_string(&transcript).expect("read"),
            format!("{{}}\n{from_cwd}")
        );
    }

    #[test]
    fn an_unread_line_ahead_of_a_parent_stays_blanked_whole() {
        let parent_of = |l: &Value| registry::parent_extractor_for("codex").and_then(|f| f(l));
        let head_of = |text: &str| -> Value {
            serde_json::from_str(text.lines().next().expect("a first line")).expect("json")
        };
        let (child, text) = (crate::harness::jsonl_files_under(
            &sources_root().join("codex/fixtures/subagent-hermetic"),
        ))
        .into_iter()
        .filter(|f| !is_hook_payloads(f))
        .map(|f| {
            let text = std::fs::read_to_string(&f).expect("read");
            (f, text)
        })
        .find(|(_, text)| parent_of(&head_of(text)).is_some())
        .expect("a child rollout whose head names its parent");
        let (_, rest) = text.split_once('\n').expect("a first line");
        let mut head = head_of(&text);
        head["payload"]
            .as_object_mut()
            .expect("a payload")
            .remove("cwd");
        let cwdless = format!("{head}\n{rest}");
        let stripped = |planted: &str| {
            let (_d, rollout) = stripped_copy_of(&child);
            std::fs::write(&rollout, format!("{planted}{cwdless}")).expect("write");
            strip_unread("codex", std::slice::from_ref(&rollout)).expect("strip");
            std::fs::read_to_string(&rollout).expect("read")
        };

        let bare = stripped("");
        assert_eq!(
            stripped(&format!("{UNREAD_LINE}\n")),
            format!("{{}}\n{bare}")
        );
    }

    /// A string field off the first hook payload, so an assertion follows the
    /// capture rather than pinning one recording's id. Refuses a blank: read
    /// after the strip, `contains("")` would pass on exactly the wrongly
    /// stripped shape.
    fn first_hook_field(hooks: &Path, key: &str) -> String {
        let line = std::fs::read_to_string(hooks).expect("read");
        let line = line.lines().next().expect("a hook line");
        let value = serde_json::from_str::<serde_json::Value>(line).expect("json")[key]
            .as_str()
            .unwrap_or_else(|| panic!("{key} on the first hook payload"))
            .to_string();
        assert!(
            !value.is_empty(),
            "{key} on the first hook payload is blank"
        );
        value
    }

    /// Each of `reads`, a capture's files' sentinel reads by path under `dir`,
    /// that its `record` lacks, as `<label>/<file> <unit>:<pointer>`.
    fn unrecorded(
        label: &str,
        dir: &Path,
        record: &Provenance,
        reads: &BTreeMap<PathBuf, BTreeSet<String>>,
    ) -> Vec<String> {
        let kept = &record.recorded().sentinel_reads;
        let mut stale = Vec::new();
        for (file, now) in reads {
            let at = crate::harness::slashed_under(dir, file).expect("under");
            let then = kept.get(&at);
            for read in now.iter().filter(|r| !then.is_some_and(|t| t.contains(*r))) {
                stale.push(format!("{label}/{at} {read}"));
            }
        }
        stale
    }

    /// Stripping a committed scenario keeps its events and its bytes. And a
    /// field a capture's strip blanked, once a decoder reads it, holds no value
    /// that decoder can see: the golden encodes "absent" where the wire carried
    /// one, so the scenario is owed a re-recording, judged against the reads its
    /// record kept when the strip ran. One walk strips a copy of each scenario
    /// and judges the reads that strip probed: a scenario strips to its own
    /// bytes, so they are the committed bytes'.
    #[test]
    fn a_committed_scenario_strips_to_its_events_and_bytes_and_blanked_no_field_a_decoder_reads() {
        let root = sources_root();
        let (mut failures, mut stale) = (Vec::new(), Vec::new());
        let mut walked = BTreeSet::new();
        for capture in captures(&root) {
            let (scenario, source) = (&capture.dir, &capture.source);
            let label = crate::harness::slashed_under(&root, scenario).expect("under root");
            let record = Provenance::read_if_any(&capture.provenance_path())
                .expect("a committed record parses");
            let Some(record) = record else {
                failures.push(format!("{label}: no record to judge its reads against"));
                continue;
            };
            let held = capture.files();
            if held.is_empty() {
                failures.push(format!("{label}: a provenance with no bytes under it"));
                continue;
            }
            let d = tempfile::tempdir().expect("tempdir");
            let files: Vec<PathBuf> = held
                .iter()
                .map(|from| {
                    let to = d.path().join(from.strip_prefix(scenario).expect("under"));
                    std::fs::create_dir_all(to.parent().expect("parent")).expect("mkdir");
                    std::fs::copy(from, &to).expect("copy");
                    to
                })
                .collect();
            if registry::descriptor_for(source).is_none() {
                failures.push(format!(
                    "{label}: {source:?} is not a registered source, so every rule keyed on it \
                     misses"
                ));
            }
            for f in files
                .iter()
                .filter(|f| Drive::for_file(source, f).is_none())
            {
                failures.push(format!(
                    "{label}: {} cannot be routed as {source}, so the walk would skip it",
                    f.display()
                ));
            }
            let before = scenario_events(source, &files);
            let strip = strip_unread(source, &files).expect("strip");
            let after = scenario_events(source, &files);
            if after != before {
                failures.push(format!(
                    "{label}: the strip changed its events from {before:?} to {after:?}"
                ));
            }
            let rewritten = files.iter().zip(&held).any(|(stripped, committed)| {
                std::fs::read(stripped).ok() != std::fs::read(committed).ok()
            });
            if rewritten {
                failures.push(format!(
                    "{label}: the strip rewrites it ({} subtrees blanked, {} units went, each \
                     non-empty one also counted as blanked); `just restrip-fixtures`",
                    strip.blanked,
                    strip.units_gone()
                ));
            }
            stale.extend(unrecorded(&label, d.path(), &record, &strip.sentinel_reads));
            walked.insert(label);
        }
        for sentinel in [
            "codex/fixtures/tool-run-hermetic",
            "claude_code/fixtures/tool-run-hermetic",
            "omp/fixtures/tool-run-hermetic",
            "cursor/fixtures/delegation",
            "copilot/fixtures/subagent-hermetic",
            "copilot/fixtures/tool-run-hermetic",
            "grok/fixtures/tool-run-hermetic",
        ] {
            if !walked.contains(sentinel) {
                failures.push(format!("walk missed {sentinel}: {walked:?}"));
            }
        }
        if !stale.is_empty() {
            failures.push(format!(
                "a decoder reads what these captures' strip blanked; re-record each scenario:\n  {}",
                stale.join("\n  ")
            ));
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    /// `capture`, a dir under the corpus, copied to the same path under `root`.
    fn corpus_copy(root: &Path, capture: &str) -> PathBuf {
        let (from, to) = (sources_root().join(capture), root.join(capture));
        for file in crate::harness::files_under(&from) {
            let at = to.join(file.strip_prefix(&from).expect("under"));
            std::fs::create_dir_all(at.parent().expect("a parent")).expect("mkdir");
            std::fs::copy(&file, at).expect("copy");
        }
        to
    }

    /// Each file of `dir` with its bytes, in path order.
    fn bytes_of(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
        let mut out: Vec<_> = std::fs::read_dir(dir)
            .expect("read")
            .flatten()
            .map(|e| (e.path(), std::fs::read(e.path()).expect("bytes")))
            .collect();
        out.sort();
        out
    }

    /// A restrip keeps a read the decoders stopped making out of the record, and
    /// never writes one in: a read the record lacks is the detector's to name.
    #[test]
    fn a_restrip_only_shrinks_a_records_sentinel_reads() {
        let d = tempfile::tempdir().expect("tempdir");
        let scenario = corpus_copy(d.path(), "grok/fixtures/tool-run-hermetic");
        let prov = scenario.join("provenance.json");
        let reads = || {
            Provenance::read(&prov)
                .expect("parses")
                .recorded()
                .sentinel_reads
                .clone()
        };
        let real = reads();
        assert!(!real.is_empty(), "grok's hooks carry a read blank `cwd`");
        strip_corpus(d.path(), |_, _| {}).expect("strip corpus");
        assert_eq!(
            reads(),
            real,
            "a restrip keeps every read the decoders still make"
        );
        let mut record = Provenance::read(&prov).expect("parses");
        let Provenance::Recorded(r) = &mut record;
        for kept in r.sentinel_reads.values_mut() {
            kept.insert("1:/no-longer-read".into());
        }
        r.sentinel_reads
            .insert("gone.jsonl".into(), ["1:/x".into()].into());
        record.write_to(&prov).expect("write");
        strip_corpus(d.path(), |_, _| {}).expect("strip corpus");
        assert_eq!(reads(), real, "the bogus reads go, the real ones stay");

        let mut record = Provenance::read(&prov).expect("parses");
        let Provenance::Recorded(r) = &mut record;
        r.sentinel_reads.clear();
        record.write_to(&prov).expect("write");
        strip_corpus(d.path(), |_, _| {}).expect("strip corpus");
        assert!(reads().is_empty(), "a restrip never adds a read");
    }

    /// A line a decoder stopped reading goes at a restrip: each read its record
    /// keeps below that line moves up with it and one above stays put. Left on
    /// its old line, the shrink-only rule would lose a read the decoders still
    /// make.
    #[test]
    fn a_restrip_moves_the_records_reads_up_past_a_line_that_went() {
        const UNREAD: &str = r#"{"type":"queue-operation","operation":"enqueue","timestamp":"2026-11-25T18:50:49.400Z"}"#;
        let line_of = |read: &str| -> usize {
            let (line, _) = read.split_once(':').expect("<unit>:<pointer>");
            line.parse().expect("a line")
        };
        let d = tempfile::tempdir().expect("tempdir");
        let scenario = corpus_copy(d.path(), "claude_code/fixtures/tool-run-hermetic");
        let prov = scenario.join(crate::harness::PROVENANCE);
        let reads = || {
            Provenance::read(&prov)
                .expect("parses")
                .recorded()
                .sentinel_reads
                .clone()
        };
        let transcript = transcript_in("claude-code", &scenario);
        let (clean, real) = (std::fs::read_to_string(&transcript).expect("read"), reads());
        let lines: BTreeSet<usize> = real.values().flatten().map(|r| line_of(r)).collect();
        let (Some(&above), Some(&below)) = (lines.first(), lines.last()) else {
            panic!("its transcript carries reads: {real:?}");
        };
        assert!(above < below, "a read on each side of the planted line");

        let planted: String = (clean.lines().enumerate())
            .map(|(i, l)| match i + 1 == above {
                true => format!("{l}\n{UNREAD}\n"),
                false => format!("{l}\n"),
            })
            .collect();
        std::fs::write(&transcript, planted).expect("write");
        let mut record = Provenance::read(&prov).expect("parses");
        let Provenance::Recorded(r) = &mut record;
        for kept in r.sentinel_reads.values_mut() {
            *kept = (kept.iter())
                .map(|read| {
                    let (_, at) = read.split_once(':').expect("<unit>:<pointer>");
                    let line = line_of(read);
                    format!("{}:{at}", if line > above { line + 1 } else { line })
                })
                .collect();
        }
        record.write_to(&prov).expect("write");
        strip_corpus(d.path(), |_, _| {}).expect("strip corpus");

        assert_eq!(
            std::fs::read_to_string(&transcript).expect("read"),
            clean,
            "the planted line goes"
        );
        assert_eq!(reads(), real, "each read is back on its line");
    }

    /// The detector over a copy of a committed capture whose record lost one
    /// of its reads: it names exactly that one, so an empty answer over the
    /// corpus is a verdict, not a probe that found nothing.
    #[test]
    fn the_detector_names_exactly_a_read_its_record_lacks() {
        let d = tempfile::tempdir().expect("tempdir");
        let capture = "grok/fixtures/tool-run-hermetic";
        let scenario = corpus_copy(d.path(), capture);
        let reads = strip_unread("grok", &crate::harness::jsonl_files_under(&scenario))
            .expect("strip")
            .sentinel_reads;
        let prov = scenario.join(crate::harness::PROVENANCE);
        let mut record = Provenance::read(&prov).expect("parses");
        assert_eq!(
            unrecorded(capture, &scenario, &record, &reads),
            Vec::<String>::new()
        );
        let Provenance::Recorded(r) = &mut record;
        let (file, kept) = r.sentinel_reads.iter_mut().next().expect("a recorded read");
        let dropped = kept.pop_first().expect("a read");
        let named = format!("{capture}/{file} {dropped}");
        assert_eq!(unrecorded(capture, &scenario, &record, &reads), [named]);
    }

    /// Every blank [`blank_of`] writes is probed with a value of its own type,
    /// and only a blank one is: a container the strip collapsed has no keys
    /// left to stand in for.
    #[test]
    fn every_blank_leaf_is_probed_with_a_value_of_its_type() {
        use serde_json::json;
        for leaf in [json!(""), json!(0), json!(0.0), json!(false)] {
            let sentinel = sentinel_for(&leaf).expect("probed");
            assert_eq!(
                std::mem::discriminant(&sentinel),
                std::mem::discriminant(&leaf),
                "{leaf}"
            );
            assert!(
                blank_of(&sentinel).is_some(),
                "{leaf}: {sentinel} is not blank"
            );
        }
        for leaf in [
            json!("x"),
            json!(3),
            json!(true),
            json!(null),
            json!({}),
            json!([]),
        ] {
            assert_eq!(sentinel_for(&leaf), None, "{leaf}");
        }
    }

    #[test]
    fn strip_corpus_records_its_count_in_the_provenance_and_is_idempotent() {
        let d = tempfile::tempdir().expect("tempdir");
        let scenario = corpus_copy(d.path(), "codex/fixtures/tool-run-hermetic");
        plant_unread(
            &transcript_in("codex", &scenario),
            "installed_skills",
            "example-skill-1",
        );
        let wire = bytes_of(&scenario);
        let record = || -> serde_json::Value {
            serde_json::from_str(
                &std::fs::read_to_string(scenario.join("provenance.json")).expect("read"),
            )
            .expect("json")
        };
        let recorded = record()["deidentified"]["blanked"]
            .as_u64()
            .expect("a count");

        strip_corpus(d.path(), |_, _| {}).expect("strip corpus");
        let once = bytes_of(&scenario);
        assert_ne!(once, wire, "the planted key is unread");
        let prov = record();
        assert_eq!(prov["deidentified"]["method"], "decoder-allowlist");
        assert_eq!(
            prov["deidentified"]["blanked"].as_u64(),
            Some(recorded + 1),
            "the planted key adds to the recording's count"
        );
        assert_eq!(prov["origin"], "recorded", "the rest of the record is kept");

        strip_corpus(d.path(), |_, _| {}).expect("strip corpus again");
        assert_eq!(
            bytes_of(&scenario),
            once,
            "a second pass finds nothing and rewrites nothing"
        );
    }

    #[test]
    fn a_file_with_a_non_json_line_is_left_whole_and_named_with_its_error() {
        let d = tempfile::tempdir().expect("tempdir");
        let file = d.path().join(HOOK_PAYLOADS);
        let wire = "{\"hook_event_name\":\"SessionStart\",\"stray\":1}\nnot json\n";
        std::fs::write(&file, wire).expect("write");
        let strip = strip_unread("claude-code", std::slice::from_ref(&file)).expect("strip");
        assert_eq!(strip.blanked, 0, "nothing in a skipped file is blanked");
        assert_eq!(
            std::fs::read_to_string(&file).expect("read"),
            wire,
            "left as recorded"
        );
        let [(named, error)] = strip.not_json.as_slice() else {
            panic!("one file named, got {:?}", strip.not_json);
        };
        assert_eq!(named, &file);
        assert!(!error.is_empty(), "the parse error rides along");
    }

    #[test]
    fn replace_atomically_replaces_the_file_and_leaves_no_sibling() {
        let d = tempfile::tempdir().expect("tempdir");
        let file = d.path().join("payloads.jsonl");
        std::fs::write(&file, "old\n").expect("write");
        replace_atomically(&file, b"new\n").expect("replace");
        assert_eq!(std::fs::read_to_string(&file).expect("read"), "new\n");
        let left: Vec<_> = std::fs::read_dir(d.path())
            .expect("read")
            .flatten()
            .collect();
        assert_eq!(left.len(), 1, "no sibling survives: {left:?}");
    }

    #[cfg(unix)]
    #[test]
    fn replace_atomically_keeps_the_originals_mode() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().expect("tempdir");
        let file = d.path().join("payloads.jsonl");
        std::fs::write(&file, "old\n").expect("write");
        // An execute bit: no umask gives a new file one, so a rewrite that
        // dropped the copy fails whatever the umask.
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o700)).expect("chmod");
        replace_atomically(&file, b"new\n").expect("replace");
        let mode = std::fs::metadata(&file).expect("stat").permissions().mode() & 0o777;
        assert_eq!(mode, 0o700, "the capture keeps its mode");
    }

    #[test]
    fn replace_atomically_removes_its_sibling_when_the_rename_fails() {
        let d = tempfile::tempdir().expect("tempdir");
        // A directory where the file should be: the rename onto it fails.
        let file = d.path().join("payloads.jsonl");
        std::fs::create_dir(&file).expect("mkdir");
        std::fs::write(file.join("inside"), "x").expect("write");
        assert!(replace_atomically(&file, b"new\n").is_err());
        let left: Vec<String> = std::fs::read_dir(d.path())
            .expect("read")
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            left,
            vec!["payloads.jsonl".to_string()],
            "the sibling is gone"
        );
    }

    #[test]
    fn strip_corpus_reports_each_capture_before_a_later_failure() {
        let d = tempfile::tempdir().expect("tempdir");
        let good = corpus_copy(d.path(), "codex/fixtures/tool-run-hermetic");
        // Walked after codex (the walk sorts), and its record does not parse.
        let broken = d.path().join("opencode/fixtures/zz-broken");
        std::fs::create_dir_all(&broken).expect("mkdir");
        std::fs::write(broken.join("provenance.json"), "not json").expect("write");
        let mut heard = Vec::new();
        let result = strip_corpus(d.path(), |c, _| heard.push(c.dir.clone()));
        assert!(result.is_err(), "the broken record fails the pass");
        assert_eq!(
            heard,
            vec![good],
            "the capture already rewritten was reported"
        );
    }

    #[test]
    fn two_siblings_of_one_file_differ_and_name_the_process() {
        let file = Path::new("/x/payloads.jsonl");
        let (a, b) = (sibling_of(file), sibling_of(file));
        assert_ne!(a, b, "each call gets its own sibling");
        for s in [&a, &b] {
            assert_eq!(
                s.parent(),
                file.parent(),
                "beside the file, for an atomic rename"
            );
            assert!(
                s.to_string_lossy()
                    .contains(&format!(".{}-", std::process::id())),
                "{} names this process",
                s.display()
            );
        }
    }
}
