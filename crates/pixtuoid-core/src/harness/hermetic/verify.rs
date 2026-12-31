//! Judging hermetic runs: each scenario's run alone ([`verify`]), each
//! source's runs together ([`verify_source`]), and an install's lifecycle
//! ([`verify_lifecycle`]). A run's bytes ride the one
//! pipeline (`Drive`), and the scene a headless pixtuoid painted from the same
//! run is read as text. Ids, timestamps and model text change every run, so
//! nothing here compares bytes or goldens: only shapes, events and the fields
//! a decoder reads.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::dropped;
use super::{
    LIFECYCLE_RECORD, MANIFEST, Manifest, Profile, SCENE_LOG, STEPS, Scenario, Shape, StepRecord,
    Surface, TURN_BUDGET, literals, profile, tui,
};
use crate::harness::captures::{json_units, jsonl_files_under};
use crate::harness::provenance::Dropped;
use crate::harness::reads::{
    blank_of, child_pointer, embedded_json, is_hook_payloads, is_shim_stamp, string_leaves,
};
use crate::harness::{
    CaptureRecord, Drive, Driven, FileKind, HOOK_PAYLOADS, ProcessExit, Reach, WireBody, WireLine,
    captures, read_json,
};
use crate::source::ToolDetail;
use crate::source::decoder::UNNAMED_TOOL;
use crate::source::registry::ChildEndInference;
use crate::state::{SlotLabel, ToolKind};
use crate::{AgentEvent, AgentId};

/// The tracing target every drift breadcrumb rides (`source::drift::TARGET`).
const BREADCRUMB_TARGET: &str = crate::source::drift::TARGET;

/// A verdict's outcome, ordered by severity: a verdict is its worst finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Label {
    /// Every check held.
    Pass,
    /// A decoder dropped a type the recording never did (`dropped`): a review
    /// for a decoder arm, never a failure.
    New,
    /// An owed gap closed (`not_yet`, `not_yet_fields`, `not_yet_literals`,
    /// `result_unseen`): good news, the profile shrinks.
    Stale,
    /// The CLI could not run (install, network, a login wall): not judged.
    Blocked,
    /// The CLI asked the model something no script line answers: its request
    /// flow changed upstream.
    Script,
    /// pixtuoid read the run wrong, upstream stopped sending what it reads, or
    /// its install no longer connects and disconnects as pixtuoid drives it.
    Fail,
}

/// One verdict: its findings, worst first.
#[derive(Debug)]
pub struct Verdict {
    findings: Vec<(Label, String)>,
}

impl Verdict {
    /// A verdict of `findings`, in any order.
    pub fn new(mut findings: Vec<(Label, String)>) -> Self {
        findings.sort_by_key(|f| std::cmp::Reverse(f.0));
        Self { findings }
    }

    /// The worst finding's label; Pass with none.
    pub fn label(&self) -> Label {
        self.findings.first().map_or(Label::Pass, |f| f.0)
    }

    /// Every finding, worst first.
    pub fn findings(&self) -> &[(Label, String)] {
        &self.findings
    }

    /// Whether the run passed: no finding worse than [`Label::New`].
    pub fn passed(&self) -> bool {
        self.label() <= Label::New
    }

    /// Whether the run was judged: a Blocked finding returns before any check,
    /// though a Script found first may outrank it.
    pub fn judged(&self) -> bool {
        !self.findings.iter().any(|f| f.0 == Label::Blocked)
    }
}

fn invalid(message: String) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, message)
}

/// Judge one scenario's run in `dir`.
///
/// # Errors
///
/// If the manifest, a capture file or the scene log cannot be read, or the
/// manifest names no profiled scenario.
pub fn verify(dir: &Path) -> std::io::Result<Verdict> {
    let manifest: Manifest = read_json(&dir.join(MANIFEST))?;
    let p = profile(&manifest.source)
        .ok_or_else(|| invalid(format!("{}: not a profiled source", manifest.source)))?;
    let scenario = p
        .scenario(&manifest.scenario)
        .ok_or_else(|| invalid(format!("{}: no scenario {}", p.source, manifest.scenario)))?;
    let scene = std::fs::read_to_string(dir.join(SCENE_LOG))?;
    let mut findings = Vec::new();
    judge(p, scenario, &manifest, dir, &scene, &mut findings)?;
    Ok(Verdict::new(findings))
}

/// Judge an install lifecycle's run in `dir`: each of [`STEPS`] reported its
/// outcome, each connect left an install `sources --json` finds sound, and the
/// turn after the last uninstall delivered no hook.
///
/// # Errors
///
/// If its record is missing, a present file can't be read, or its scenario is unprofiled.
pub fn verify_lifecycle(dir: &Path) -> std::io::Result<Verdict> {
    let records: Vec<StepRecord> = read_json(&dir.join(LIFECYCLE_RECORD))?;
    let mut findings = Vec::new();
    for (i, want) in STEPS.iter().enumerate() {
        let n = i + 1;
        let Some(got) = records.get(i).filter(|r| r.step == *want) else {
            findings.push((
                Label::Fail,
                format!("step {n} ({}) left no record", want.command()),
            ));
            continue;
        };
        if got.outcome.as_deref() != Some(want.outcome()) {
            findings.push((
                Label::Fail,
                format!(
                    "{} (step {n}) reported {}, not {}: {}",
                    want.command(),
                    got.outcome.as_deref().unwrap_or("no row"),
                    want.outcome(),
                    got.message.as_deref().unwrap_or("no message")
                ),
            ));
        }
        if let Some(health) = &got.health {
            findings.push((
                Label::Fail,
                format!(
                    "{} (step {n}) left the install unsound: {health}",
                    want.command()
                ),
            ));
        }
    }
    let manifest: Manifest = match read_json(&dir.join(MANIFEST)) {
        Ok(manifest) => manifest,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            findings.push((
                Label::Blocked,
                "the turn after the last uninstall did not run".into(),
            ));
            return Ok(Verdict::new(findings));
        }
        Err(e) => return Err(e),
    };
    let scenario = profile(&manifest.source)
        .and_then(|p| p.scenario(&manifest.scenario))
        .ok_or_else(|| {
            invalid(format!(
                "{}: no scenario {}",
                manifest.source, manifest.scenario
            ))
        })?;
    // A budget's kill or an incomplete capture says nothing of the uninstall.
    if manifest.capture.killed_turn().is_some() {
        findings.push((Label::Blocked, uncompleted_turn(&manifest, scenario)));
        return Ok(Verdict::new(findings));
    }
    if let Some(finding) = incomplete_capture(&manifest.capture) {
        findings.push(finding);
        return Ok(Verdict::new(findings));
    }
    // The scenario's own turn just completed in this sandbox, so one that
    // cannot now is the uninstall's doing; with no turn, no hook proves nothing.
    if !completed_turn(&manifest, scenario.shape, &mut findings) {
        findings.push((
            Label::Fail,
            format!(
                "the turn after the last uninstall did not complete ({}, {} model \
                 requests): the uninstall left the CLI unable to run",
                manifest.capture.end, manifest.requests
            ),
        ));
        return Ok(Verdict::new(findings));
    }
    let mut delivered = 0;
    for file in jsonl_files_under(dir)
        .into_iter()
        .filter(|f| is_hook_payloads(f))
    {
        delivered += json_units(&manifest.source, &file)?.len();
    }
    if delivered > 0 {
        findings.push((
            Label::Fail,
            format!("{delivered} hook payloads arrived after the last uninstall"),
        ));
    }
    Ok(Verdict::new(findings))
}

/// Judge `p`'s runs together, `dirs` being all of them, for what no one
/// scenario owns: a `not_yet` hook any run fired is Stale; the field census
/// over `p`'s committed captures, where a kind or a field upstream renamed or
/// dropped fails though the decoder still parses the unit; and the literal
/// census (`literal_census`) over the fixtures of the scenarios that ran,
/// where a value upstream renamed fails though every path still arrives.
///
/// # Errors
///
/// If a run's or a committed capture's file cannot be read, or the decoders
/// cannot be parsed.
pub fn verify_source(p: &Profile, dirs: &[PathBuf]) -> std::io::Result<Verdict> {
    let mut fired = BTreeSet::new();
    let mut carried = Fields::default();
    // What the runs would leave once stripped as a fixture is: the at-rest
    // census judges fixtures, so only this makes an owed literal Stale.
    let mut kept = Fields::default();
    let mut ran = Vec::new();
    for dir in dirs {
        let manifest: Manifest = read_json(&dir.join(MANIFEST))?;
        ran.extend(p.scenarios.iter().filter(|s| s.name == manifest.scenario));
        for file in crate::harness::capture_files_under(p.source, dir) {
            let mut units = json_units(p.source, &file)?;
            for unit in &units {
                if is_hook_payloads(&file)
                    && let Some(event) = (p.event_name)(unit)
                {
                    fired.insert(event.into_owned());
                }
                carried.add(p, &file, unit, true);
            }
            if crate::harness::reads::strip_units(p.source, &file, &mut units) {
                for unit in &units {
                    kept.add(p, &file, unit, false);
                }
            }
        }
    }
    let mut findings = census(
        &committed_reads(p)?,
        &carried,
        p.not_yet,
        p.not_yet_fields,
        p.source,
    );
    for hook in p.not_yet {
        if fired.contains(*hook) {
            findings.push((
                Label::Stale,
                format!("{hook} fired: it leaves the profile's not_yet"),
            ));
        }
    }
    findings.extend(literal_census(
        p,
        literals::population()?,
        &scenario_reads(p, ran.into_iter())?,
        &carried,
        &kept,
    ));
    Ok(Verdict::new(findings))
}

/// The literal census over runs: each value a decoder's literal matches in
/// the `committed` fixtures must arrive in some run, raw (`carried`) or as the
/// strip leaves it (`kept`, as `committed` is), at the same kind and pointer,
/// and each key it names there in some run at all; a `not_yet_literals` entry
/// the runs would keep once stripped is Stale.
fn literal_census(
    p: &Profile,
    population: &BTreeSet<literals::Literal>,
    committed: &Fields,
    carried: &Fields,
    kept: &Fields,
) -> Vec<(Label, String)> {
    let mine: Vec<&literals::Literal> = population.iter().filter(|l| l.is_of(p.source)).collect();
    let mut findings = Vec::new();
    for (kind, values) in &committed.values {
        for (at, value) in values {
            for l in mine.iter().filter(|l| l.matches(value)) {
                let arrived = [carried, kept].iter().any(|f| {
                    (f.values.get(kind))
                        .is_some_and(|s| s.iter().any(|(q, v)| q == at && l.matches(v)))
                });
                if !arrived {
                    findings.push((
                        Label::Fail,
                        format!(
                            "{kind} {at}: `{}` ({}): a decoder reads it in a scenario fixture, \
                             and no run of {} carried it there",
                            l.text, l.module, p.source
                        ),
                    ));
                }
            }
        }
    }
    for l in mine.iter().filter(|l| l.how == literals::Match::Exact) {
        if committed.keys.contains(&l.text) && !carried.keys.contains(&l.text) {
            findings.push((
                Label::Fail,
                format!(
                    "`{}` ({}): a decoder reads this key in a scenario fixture, and no run of {} \
                     carried it",
                    l.text, l.module, p.source
                ),
            ));
        }
    }
    let held = kept.keys_and_values();
    for owed in p.not_yet_literals {
        if mine
            .iter()
            .any(|l| l.text == *owed && held.iter().any(|s| l.matches(s)))
        {
            findings.push((
                Label::Stale,
                format!("`{owed}` was carried: it leaves the profile's not_yet_literals"),
            ));
        }
    }
    findings
}

/// The field census proper: each kind a committed capture has must be produced
/// by some run, unless it is a hook `owed_hooks` names or a transcript or meta
/// file kind whose every read field, a transcript's `/type` included,
/// `owed_fields` names; each read field of a produced kind carried, unless
/// `owed_fields` names it; an owed field carried is Stale. A committed
/// transcript line the strip left untyped has no kind to match: some run's
/// transcript line must carry all of its read fields together, as a reader
/// that keys on those fields alone takes any line that has them (a head scan's
/// `cwd_extractor`).
fn census(
    reads: &Fields,
    carried: &Fields,
    owed_hooks: &[&str],
    owed_fields: &[(&str, &str)],
    source: &str,
) -> Vec<(Label, String)> {
    let mut findings = Vec::new();
    for (kind, paths) in &reads.by_kind {
        let Some(seen) = carried.by_kind.get(kind) else {
            let owed = match kind.strip_prefix(HOOK) {
                Some(h) => owed_hooks.contains(&h),
                None => {
                    !paths.is_empty()
                        && paths
                            .iter()
                            .all(|p| owed_fields.contains(&(kind.as_str(), p.as_str())))
                }
            };
            if !owed {
                findings.push((
                    Label::Fail,
                    format!(
                        "{kind}: a committed capture has it, and no run of {source} produced it"
                    ),
                ));
            }
            continue;
        };
        for path in paths {
            let is_owed = owed_fields.contains(&(kind.as_str(), path.as_str()));
            match (seen.contains(path), is_owed) {
                (true, true) => findings.push((
                    Label::Stale,
                    format!("{kind} {path} was carried: it leaves the profile's not_yet_fields"),
                )),
                (false, false) => findings.push((
                    Label::Fail,
                    format!(
                        "{kind} {path}: a decoder reads it in a committed capture, \
                         and no run of {source} carried it"
                    ),
                )),
                _ => {}
            }
        }
    }
    for unit in &reads.units {
        if !carried.units.iter().any(|u| unit.is_subset(u)) {
            let paths: Vec<&str> = unit.iter().map(String::as_str).collect();
            findings.push((
                Label::Fail,
                format!(
                    "a committed transcript line with no type reads {}, \
                     and no run of {source} carried them in one unit",
                    paths.join(" ")
                ),
            ));
        }
    }
    findings
}

/// What a set of captures holds, for the field and literal censuses.
#[derive(Debug, Default)]
pub(crate) struct Fields {
    /// Every leaf of each kind of unit.
    by_kind: BTreeMap<String, BTreeSet<String>>,
    /// The leaves of each transcript line taken whole: every one of a run's, or
    /// a committed capture's untyped ones.
    units: BTreeSet<BTreeSet<String>>,
    /// Every string leaf of each kind of unit, as `(pointer, value)`; a string
    /// that holds JSON (codex's `arguments`) is read on, under its pointer.
    values: BTreeMap<String, BTreeSet<(String, String)>>,
    /// Every key any unit spells, blank or not, and each `.`-joined chain of
    /// nested ones (`location.directory`): a key the strip blanked still
    /// arrived.
    keys: BTreeSet<String>,
}

impl Fields {
    /// Add `unit` of `file`; one with no value, as the strip leaves a unit no
    /// decoder reads, adds only its keys. A committed (`run == false`) transcript
    /// line the strip left untyped goes to `units` alone, since its blank `type`
    /// is no kind a run's unit could have.
    fn add(&mut self, p: &Profile, file: &Path, unit: &Value, run: bool) {
        key_chains(unit, &mut Vec::new(), &mut self.keys);
        let stamped = is_hook_payloads(file);
        let leaves: BTreeSet<String> = leaves(unit, stamped).into_iter().collect();
        if leaves.is_empty() {
            return;
        }
        let kind = kind_of(p, file, unit);
        let untyped = kind == TX;
        if kind.starts_with(TX) && (run || untyped) {
            self.units.insert(leaves.clone());
        }
        if run || !untyped {
            let values = self.values.entry(kind.clone()).or_default();
            string_leaves(unit, "", values);
            self.by_kind.entry(kind).or_default().extend(leaves);
        }
    }

    /// Every key it holds, and every string value.
    pub(crate) fn keys_and_values(&self) -> BTreeSet<String> {
        let mut out = self.keys.clone();
        out.extend(self.values.values().flatten().map(|(_, v)| v.clone()));
        out
    }

    /// Whether a unit of `kind` carried `path`.
    #[cfg(test)]
    pub(crate) fn has(&self, kind: &str, path: &str) -> bool {
        self.by_kind.get(kind).is_some_and(|p| p.contains(path))
    }
}

/// A transcript line's kind prefix, and the whole kind of one whose `type`
/// is blank.
const TX: &str = "tx:";
const HOOK: &str = "hook:";
/// A meta file's whole kind: its one value has no `type` to split it by.
const META: &str = "meta:";

/// The fields a decoder reads in `p`'s committed captures: a committed
/// recording is `reads::strip_unread`'s fixed point, so its non-blank leaves
/// are the read fields it recorded with a value, the shim's stamps aside; one
/// read but recorded blank is not seen.
pub(crate) fn committed_reads(p: &Profile) -> std::io::Result<Fields> {
    let corpus = crate::harness::sources_root();
    let mut reads = Fields::default();
    for capture in captures(&corpus) {
        if capture.source != p.source {
            continue;
        }
        for file in capture.files() {
            for unit in json_units(p.source, &file)? {
                reads.add(p, &file, &unit, false);
            }
        }
    }
    Ok(reads)
}

/// A unit's kind: the hook event of a payload, [`META`] for a meta file, the
/// `type` of any other unit.
fn kind_of(p: &Profile, file: &Path, unit: &Value) -> String {
    if is_hook_payloads(file) {
        format!("{HOOK}{}", (p.event_name)(unit).as_deref().unwrap_or("?"))
    } else if Drive::for_file(p.source, file).is_some_and(|d| d.kind() == FileKind::MetaFile) {
        META.to_owned()
    } else {
        format!("{TX}{}", unit["type"].as_str().unwrap_or("?"))
    }
}

/// Every leaf of `v` holding a value (`reads::blank_of`), by its
/// pointer with `*` for an array index. A `stamped` hook payload's shim
/// stamps are skipped, as the probe skips them (`reads::is_shim_stamp`).
fn leaves(v: &Value, stamped: bool) -> Vec<String> {
    fn walk(v: &Value, at: &str, stamped: bool, out: &mut Vec<String>) {
        if blank_of(v).is_none() {
            return;
        }
        match v {
            Value::Object(m) => {
                for (k, x) in m {
                    if !(stamped && is_shim_stamp(at, k)) {
                        walk(x, &child_pointer(at, k), stamped, out);
                    }
                }
            }
            Value::Array(a) => {
                for x in a {
                    walk(x, &format!("{at}/*"), stamped, out);
                }
            }
            _ => out.push(at.to_owned()),
        }
    }
    let mut out = Vec::new();
    walk(v, "", stamped, &mut out);
    out
}

/// Each key of `v`, and each `.`-joined chain of nested keys ending in it,
/// `path` the keys above.
fn key_chains(v: &Value, path: &mut Vec<String>, out: &mut BTreeSet<String>) {
    match v {
        Value::Object(m) => {
            for (k, x) in m {
                path.push(k.clone());
                for i in 0..path.len() {
                    out.insert(path[i..].join("."));
                }
                key_chains(x, path, out);
                path.pop();
            }
        }
        Value::Array(a) => a.iter().for_each(|x| key_chains(x, path, out)),
        Value::String(s) => {
            if let Some(inner) = embedded_json(s) {
                key_chains(&inner, path, out);
            }
        }
        _ => {}
    }
}

/// The reads of `p`'s fixtures of `scenarios`, each a recording `--record`
/// wrote.
///
/// # Errors
///
/// If a fixture file cannot be read.
pub(crate) fn scenario_reads<'a>(
    p: &Profile,
    scenarios: impl Iterator<Item = &'a Scenario>,
) -> std::io::Result<Fields> {
    let mut reads = Fields::default();
    for s in scenarios {
        let fixture = crate::harness::sources_root().join(s.fixture(p.source));
        for file in crate::harness::capture_files_under(p.source, &fixture) {
            for unit in json_units(p.source, &file)? {
                reads.add(p, &file, &unit, false);
            }
        }
    }
    Ok(reads)
}

/// Whether `manifest`'s CLI ran its turn of `shape` as scripted, against the
/// scripted model where the shape asks it anything, and its second turn
/// where one ran; a request no script line matched is Script either way.
fn completed_turn(manifest: &Manifest, shape: Shape, findings: &mut Vec<(Label, String)>) -> bool {
    if manifest.unmatched > 0 {
        findings.push((
            Label::Script,
            format!(
                "{} model request(s) matched no script line: the request flow changed",
                manifest.unmatched
            ),
        ));
    }
    manifest.capture.exited_as_scripted(shape) && (manifest.requests > 0 || !shape.asks_the_model())
}

/// Why `capture` is no whole capture, when its recorder said so.
fn incomplete_capture(capture: &CaptureRecord) -> Option<(Label, String)> {
    capture
        .incomplete
        .as_ref()
        .map(|why| (Label::Blocked, format!("the capture is incomplete: {why}")))
}

/// Why `manifest`'s turn did not complete, in its driver's words when it
/// gave up on it.
fn uncompleted_turn(manifest: &Manifest, scenario: &Scenario) -> String {
    let capture = &manifest.capture;
    let requests = manifest.requests;
    if let Some(turn) = capture.killed_turn() {
        return format!(
            "the CLI's {turn} was killed: the {:?} budget ran out after {requests} model requests",
            TURN_BUDGET.here()
        );
    }
    let second = capture
        .second_turn
        .as_ref()
        .map_or(String::new(), |r| format!(", second turn {}", r.end));
    let end = capture.end;
    match &capture.give_up_reason {
        Some(why) => format!(
            "the turn's driver gave up on it ({end}{second}, {requests} model requests): {why}"
        ),
        None if scenario.shape.asks_the_model() => format!(
            "the CLI did not complete a turn against the scripted model ({end}{second}, \
             {requests} model requests): it could not run, or its model calls went elsewhere \
             through a home the sandbox did not redirect"
        ),
        None => format!("the CLI did not complete its turn ({end}{second}): it could not run"),
    }
}

fn judge(
    p: &Profile,
    scenario: &Scenario,
    manifest: &Manifest,
    dir: &Path,
    scene: &str,
    findings: &mut Vec<(Label, String)>,
) -> std::io::Result<()> {
    // Before the Blocked return: a CLI the script lost may then exit non-zero.
    let completed = completed_turn(manifest, scenario.shape, findings);
    let unanswered = match scenario.surface {
        Surface::Tui { .. } if manifest.capture.end == ProcessExit::Exited(tui::UNANSWERED) => {
            scenario.answer().awaits()
        }
        Surface::Tui { .. } | Surface::Headless => None,
    };
    if let Some(awaited) = unanswered
        && manifest.requests > 0
        && manifest.unmatched == 0
    {
        findings.push((Label::Fail, format!("the turn never showed {awaited}")));
        return Ok(());
    }
    // A CLI that never ran says nothing about pixtuoid, so nothing below is judged.
    if !completed {
        findings.push((Label::Blocked, uncompleted_turn(manifest, scenario)));
        return Ok(());
    }
    if let Some(finding) = incomplete_capture(&manifest.capture) {
        findings.push(finding);
        return Ok(());
    }
    // A headless second turn that never ran had no session the first turn's
    // wire named, which is pixtuoid's to name; one that ran `completed_turn` held.
    if scenario.headless_second().is_some() && manifest.capture.second_turn.is_none() {
        findings.push((
            Label::Fail,
            "the first turn's wire named no session for its second turn".into(),
        ));
        return Ok(());
    }
    // A server the turns left up ends their sessions only when it dies, outside
    // the run.
    if let Some(words) = p.server_stop
        && let Some(how) = match &manifest.capture.server_stop {
            None => Some("never ran".to_owned()),
            Some(stop) if stop.exit != ProcessExit::Exited(0) => Some(stop.exit.to_string()),
            Some(stop) if !stop.outlived.is_empty() => {
                Some(format!("left pid {:?} running", stop.outlived))
            }
            Some(_) => None,
        }
    {
        findings.push((
            Label::Fail,
            format!(
                "`{}` {how}: the CLI's server outlived the run",
                words.join(" ")
            ),
        ));
    }
    if p.result_unseen && manifest.results_seen > 0 {
        findings.push((
            Label::Stale,
            "aimock saw a tool result: the profile leaves result_unseen, and its reply \
             waits on the note"
                .into(),
        ));
    }

    let payloads = hook_lines(p.source, dir)?;
    let observed: BTreeSet<String> = payloads
        .iter()
        .filter_map(|l| serde_json::from_str::<Value>(l.as_str()).ok())
        .filter_map(|v| (p.event_name)(&v).map(Cow::into_owned))
        .collect();
    for want in scenario.expects {
        if !observed.contains(*want) {
            findings.push((
                Label::Fail,
                format!("the scenario must fire {want}; it did not"),
            ));
        }
    }

    let mut events: Vec<AgentEvent> = Vec::new();
    let mut reaches: Vec<(AgentId, Reach)> = Vec::new();
    // The most one transport's drive raised: a wait both carry counts once.
    let mut waits = 0;
    let mut absorb = |what: &str, d: Driven, findings: &mut Vec<(Label, String)>| {
        for f in &d.decode_errors {
            findings.push((Label::Fail, format!("{what}: {f}")));
        }
        if d.unparseable > 0 {
            findings.push((
                Label::Fail,
                format!("{what}: {} line(s) not JSON", d.unparseable),
            ));
        }
        reaches.extend(d.reaches.iter().copied());
        waits = waits.max(d.waits);
        events.extend(d.into_wire());
    };
    if !payloads.is_empty() {
        absorb(HOOK_PAYLOADS, Drive::hooks().lines(&payloads), findings);
    }
    let mut cut_off = BTreeSet::new();
    let mut files = Vec::new();
    for file in crate::harness::capture_files_under(p.source, dir) {
        let body = WireBody::unchecked(std::fs::read(&file)?);
        files.push((file, body));
    }
    // A registering drive reads its meta file itself.
    for (t, body) in &files {
        let Some(drive) = Drive::for_file(p.source, t)
            .filter(|d| matches!(d.kind(), FileKind::Session | FileKind::Records))
        else {
            continue;
        };
        let driven = drive.registering().body(body);
        cut_off.extend(calls_cut_off(&driven.events));
        absorb(&t.display().to_string(), driven, findings);
    }
    for call in crate::harness::merge::calls_after_child_end(p.source, &files)? {
        findings.push((Label::Fail, format!("a child worked past its end: {call}")));
    }

    // A daemon renders presence, not a desk sprite, so its turn is judged there.
    if p.descriptor().is_daemon() {
        match settled(scenario.shape) {
            Some(settled) => judge_presence(p, scene, settled, findings),
            None => findings.push((
                Label::Fail,
                format!("presence cannot show a {} turn", scenario.name),
            )),
        }
        return Ok(());
    }
    let sessions = match scenario.shape {
        Shape::ToolRun
        | Shape::Permission
        | Shape::ModelError
        | Shape::Cancel
        | Shape::ModelSwitch => 1,
        Shape::ChildPermission
        | Shape::Subagent
        | Shape::Fleet
        | Shape::ChildError
        | Shape::ChildCancel
        | Shape::Succession => 2,
        Shape::NestedSubagent => 3,
    };
    started_in(
        &events,
        &manifest.capture.workspace,
        sessions,
        p.children_inherit_cwd,
        findings,
    );
    let reached: Vec<Reach> = reaches.iter().map(|&(_, class)| class).collect();
    match scenario.shape {
        Shape::ToolRun => tool_run(scenario.name, &events, &reached, findings),
        Shape::Permission => permission(
            &events,
            &cut_off,
            waits,
            scenario.waits(),
            manifest.capture.note_survived,
            findings,
        ),
        Shape::ChildPermission => {
            permission(
                &events,
                &cut_off,
                waits,
                scenario.waits(),
                manifest.capture.note_survived,
                findings,
            );
            subagent(
                &events,
                &reaches,
                p.descriptor().caps().child_end_inference,
                ChildStart::Called,
                findings,
            );
            child_waited(&events, &reaches, waits, scenario.waits(), findings);
        }
        Shape::Subagent => subagent(
            &events,
            &reaches,
            p.descriptor().caps().child_end_inference,
            ChildStart::Called,
            findings,
        ),
        Shape::NestedSubagent => {
            subagent(
                &events,
                &reaches,
                p.descriptor().caps().child_end_inference,
                ChildStart::Called,
                findings,
            );
            nested(&events, findings);
        }
        Shape::Fleet => subagent(
            &events,
            &reaches,
            p.descriptor().caps().child_end_inference,
            ChildStart::Scripted,
            findings,
        ),
        Shape::ModelError | Shape::Cancel => turn_ended(&events, findings),
        Shape::ChildError | Shape::ChildCancel => child_ended_early(
            &events,
            &reaches,
            p.descriptor().caps().child_end_inference,
            findings,
        ),
        Shape::Succession => succession(&events, findings),
        Shape::ModelSwitch => switched(&events, findings),
    }
    if p.descriptor().caps().brackets_turns {
        bracketed(p, scenario, &events, &reached, findings);
    }
    let prefix = format!("{}{}", p.descriptor().label_prefix, SlotLabel::SEP);
    let (who, owed) = match scenario.shape {
        Shape::Permission => (Some(prefix.as_str()), scenario.waits()),
        // The child waits under its own label.
        Shape::ChildPermission => (None, scenario.waits()),
        _ => (Some(prefix.as_str()), 1),
    };
    judge_scene(scene, who, scenario.shape.shown(), owed, findings);
    asks_nobody(scenario, scene, findings);
    if let Some(baseline) = dropped::baseline_of(p, scenario)? {
        new_types(p, dir, &baseline, findings)?;
    }
    Ok(())
}

/// Each value [`Dropped::new_in`] finds in a run in `dir` against `baseline`,
/// its recording's: New.
fn new_types(
    p: &Profile,
    dir: &Path,
    baseline: &Dropped,
    findings: &mut Vec<(Label, String)>,
) -> std::io::Result<()> {
    for (at, value) in baseline.new_in(
        p.source,
        &dropped::pairs(
            p.source,
            &crate::harness::capture_files_under(p.source, dir),
        )?,
    )? {
        findings.push((
            Label::New,
            format!("{at}: `{value}` went unread, as it never did in the recording"),
        ));
    }
    Ok(())
}

fn started_in(
    events: &[AgentEvent],
    workspace: &Path,
    sessions: usize,
    children_inherit_cwd: bool,
    findings: &mut Vec<(Label, String)>,
) {
    let ids: BTreeSet<_> = events.iter().map(AgentEvent::agent_id).collect();
    if ids.len() != sessions {
        findings.push((
            Label::Fail,
            format!(
                "{sessions} session(s) must decode to {sessions} agent(s); got {}",
                ids.len()
            ),
        ));
    }
    let want = canonical(workspace);
    // Every cwd an event keyed on `agent` names, wherever it sits in the run.
    let named = |agent: &AgentId| -> Vec<PathBuf> {
        events
            .iter()
            .filter_map(|e| match e {
                AgentEvent::SessionStart { agent_id, cwd, .. } if agent_id == agent => {
                    Some(cwd.as_path())
                }
                AgentEvent::Identity {
                    agent_id,
                    cwd: Some(cwd),
                    ..
                } if agent_id == agent => Some(cwd.as_path()),
                _ => None,
            })
            .filter(|c| !c.as_os_str().is_empty())
            .map(canonical)
            .collect()
    };
    let mut cwds: Vec<PathBuf> = Vec::new();
    let mut started = false;
    for e in events {
        let AgentEvent::SessionStart {
            agent_id,
            cwd,
            parent_id,
            ..
        } = e
        else {
            continue;
        };
        started = true;
        if parent_id.is_none() || !cwd.as_os_str().is_empty() {
            cwds.push(canonical(cwd));
            continue;
        }
        // A child's registration may carry no cwd when another event keyed on
        // it names one.
        let own = named(agent_id);
        if own.is_empty() && !children_inherit_cwd {
            findings.push((Label::Fail, "a child's cwd was never named".into()));
        }
        cwds.extend(own);
    }
    if !started {
        findings.push((Label::Fail, "no SessionStart decoded".into()));
    } else if let Some(bad) = cwds.iter().find(|c| **c != want) {
        findings.push((
            Label::Fail,
            format!(
                "cwd {} is not the workspace {}",
                bad.display(),
                want.display()
            ),
        ));
    }
}

fn tool_run(
    scenario: &str,
    events: &[AgentEvent],
    reached: &[Reach],
    findings: &mut Vec<(Label, String)>,
) {
    let started: Vec<&ToolDetail> = (events.iter())
        .filter_map(|e| match e {
            AgentEvent::ToolUseStart { detail, .. } => detail.as_ref(),
            _ => None,
        })
        .collect();
    if (started.iter()).all(|d| d.tool() == UNNAMED_TOOL) {
        findings.push((
            Label::Fail,
            "no tool start decoded with a detail naming the tool".into(),
        ));
    }
    // Only `tool-run` is sure to run a tool of the CLI's own: grok's
    // `tool-error` calls one no server has (`grok/hermetic/tool-error.json`).
    if scenario == "tool-run" && started.iter().all(|d| d.kind() == ToolKind::Other) {
        findings.push((
            Label::Fail,
            "no tool start decoded of a kind the desk shows (its source's `TOOLS`)".into(),
        ));
    }
    if !reached.contains(&Reach::Running) {
        findings.push((Label::Fail, "the slot never went Running".into()));
    }
    // A turn's end settles a call whose own end never comes.
    if !events.iter().any(|e| {
        matches!(
            e,
            AgentEvent::ToolUseEnd { .. } | AgentEvent::TurnEnd { .. }
        )
    }) {
        findings.push((Label::Fail, "the tool never ended".into()));
    }
}

/// Each call of `transcript` whose turn ended before the answer to the request
/// about it, and took it along: an Esc's refusal
/// (`copilot/fixtures/esc-refusal-hermetic`). Only a transcript's events come in
/// the CLI's own order.
fn calls_cut_off(transcript: &[AgentEvent]) -> Vec<String> {
    let cut_off = |(at, e): (usize, &AgentEvent)| {
        let AgentEvent::UserActionRequest {
            tool_use_id: Some(question),
            parent_tool_use_id: Some(call),
            ..
        } = e
        else {
            return None;
        };
        let first = transcript[at..].iter().find(|e| match e {
            AgentEvent::TurnEnd { .. } => true,
            AgentEvent::ToolUseEnd { tool_use_id, .. } => tool_use_id.as_ref() == Some(question),
            _ => false,
        });
        matches!(first, Some(AgentEvent::TurnEnd { .. })).then(|| call.clone())
    };
    transcript.iter().enumerate().filter_map(cut_off).collect()
}

/// `cut_off` is every [`calls_cut_off`], `waits` how many times the slot went
/// RequiresAction, and `owed` how many its turn raises.
fn permission(
    events: &[AgentEvent],
    cut_off: &BTreeSet<String>,
    waits: usize,
    owed: usize,
    note_survived: bool,
    findings: &mut Vec<(Label, String)>,
) {
    if !note_survived {
        findings.push((Label::Fail, "the note is gone".into()));
    }
    if waits == 0 {
        findings.push((Label::Fail, "the slot never went RequiresAction".into()));
    } else if waits < owed {
        findings.push((
            Label::Fail,
            format!("the slot went RequiresAction {waits} time(s), short of {owed}"),
        ));
    }
    // In any order: a hook payload's arrival order is its shim process's, not
    // the CLI's, so the wait, the decision and the result can land in any order.
    let calls = |pick: fn(&AgentEvent) -> Option<&String>| -> BTreeSet<&String> {
        events.iter().filter_map(pick).collect()
    };
    let asked: Vec<(&String, Option<&String>)> = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::UserActionRequest {
                tool_use_id: Some(question),
                parent_tool_use_id,
                ..
            } => Some((question, parent_tool_use_id.as_ref())),
            _ => None,
        })
        .collect();
    let ended_calls = calls(|e| match e {
        AgentEvent::ToolUseEnd {
            tool_use_id: Some(t),
            ..
        } => Some(t),
        _ => None,
    });
    let started = calls(|e| match e {
        AgentEvent::ToolUseStart {
            tool_use_id: Some(t),
            ..
        } => Some(t),
        _ => None,
    });
    let ended = if asked.is_empty() && started.is_empty() {
        // No start carries a call id (reasonix): one End per Start (a
        // guardian's read before the wait) plus the turn's, counted not paired
        // (`internal/ext/hook/runner.go:154`, `:166` at v2.44.0).
        // `a_permission_script_calls_no_tool_after_its_gated_call` forbids a
        // retry, and the note's survival proves the refused call never ran.
        let count = |is: fn(&AgentEvent) -> bool| events.iter().filter(|e| is(e)).count();
        let starts = count(|e| matches!(e, AgentEvent::ToolUseStart { .. }));
        let ends = count(|e| matches!(e, AgentEvent::ToolUseEnd { .. }));
        let turn_ends = count(|e| matches!(e, AgentEvent::TurnEnd { .. }));
        // An End naming a call no Start opened is not this branch's to count.
        ended_calls.is_empty() && ends == starts && turn_ends == 1
    } else {
        // An answer can end its request alone, so each started call is held to
        // its own end beside it. A nested call's end is its dispatcher's
        // (`omp/fixtures/nested-approve-hermetic`).
        let answered = |question, parent: Option<_>| {
            ended_calls.contains(question) || parent.is_some_and(|t| ended_calls.contains(t))
        };
        started
            .iter()
            .all(|t| ended_calls.contains(t) || cut_off.contains(*t))
            && asked
                .iter()
                .all(|&(question, parent)| answered(question, parent))
    };
    if !ended {
        findings.push((
            Label::Fail,
            "the call or turn the slot waited on never ended".into(),
        ));
    }
}

/// A run of a source that brackets its turns: once a turn asks the model, the
/// agent shows running with no item, and every turn the run opened ended.
fn bracketed(
    p: &Profile,
    scenario: &Scenario,
    events: &[AgentEvent],
    reached: &[Reach],
    findings: &mut Vec<(Label, String)>,
) {
    if scenario.shape.asks_the_model() && !reached.contains(&Reach::RunningNoItem) {
        findings.push((
            Label::Fail,
            "the open turn never showed the agent running with no item".into(),
        ));
    }
    let open = unclosed_turns(events);
    if !open.is_empty() {
        let by = p
            .turn_exits
            .iter()
            .find(|e| e.scenario == scenario.name)
            .map_or_else(String::new, |e| format!(" by its {e} exit"));
        findings.push((
            Label::Fail,
            format!("the run ended{by} with turn(s) {open:?} open"),
        ));
    }
}

/// The turns `events` start that none of them ends, by agent and key.
pub(crate) fn unclosed_turns(events: &[AgentEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::TurnStart { agent_id, turn } => Some((agent_id, turn)),
            _ => None,
        })
        .filter(|(agent, key)| {
            !events.iter().any(|e| {
                matches!(e, AgentEvent::TurnEnd { agent_id, turn: Some(k) }
                    if agent_id == *agent && k == *key)
            })
        })
        .map(|(agent, key)| format!("{agent:?} {key:?}"))
        .collect()
}

/// The turn ends, which its script leaves only one way to: a model error's
/// answers it with nothing but the error
/// (`a_model_error_script_errs_and_calls_no_tool`), and a cancel's reply
/// outlasts the run (`a_cancel_script_streams_its_reply_past_the_drivers_budget`),
/// so its end is the cancel's.
fn turn_ended(events: &[AgentEvent], findings: &mut Vec<(Label, String)>) {
    if !events
        .iter()
        .any(|e| matches!(e, AgentEvent::TurnEnd { .. }))
    {
        findings.push((Label::Fail, "the turn never ended".into()));
    }
}

/// How a delegating run's parent starts its child.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChildStart {
    /// By a dispatch call, which shows the parent Delegating.
    Called,
    /// By a script its own call launches ([`Shape::Fleet`]), which dispatches
    /// nothing.
    Scripted,
}

/// The question of a child's call was the child's wait, and no one's beside it.
fn child_waited(
    events: &[AgentEvent],
    reaches: &[(AgentId, Reach)],
    waits: usize,
    owed: usize,
    findings: &mut Vec<(Label, String)>,
) {
    let children = children_of(events);
    let asked = |child: &AgentId| reaches.contains(&(*child, Reach::RequiresAction));
    if !children.iter().any(|(child, _)| asked(child)) {
        findings.push((Label::Fail, "the child never waited".into()));
    }
    if waits > owed {
        findings.push((
            Label::Fail,
            format!("{waits} wait(s) for {owed} question(s): one beside the child"),
        ));
    }
}

/// Each (child, parent) a run's events name.
fn children_of(events: &[AgentEvent]) -> BTreeSet<(AgentId, AgentId)> {
    let ids: BTreeSet<_> = events.iter().map(AgentEvent::agent_id).collect();
    events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::SessionStart {
                agent_id,
                parent_id: Some(parent),
                ..
            } if parent != agent_id && ids.contains(parent) => Some((*agent_id, *parent)),
            _ => None,
        })
        .collect()
}

/// Each (child, parent) of a delegating run, once what every delegation shows
/// is judged: the child registered under its parent and ended, and the parent
/// went Delegating where a call dispatched the child.
fn delegated(
    events: &[AgentEvent],
    reaches: &[(AgentId, Reach)],
    inference: ChildEndInference,
    child_start: ChildStart,
    findings: &mut Vec<(Label, String)>,
) -> BTreeSet<(AgentId, AgentId)> {
    let children = children_of(events);
    let tasks: BTreeSet<(AgentId, &str)> = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::ToolUseStart {
                agent_id,
                tool_use_id: Some(t),
                detail: Some(d),
                ..
            } if d.is_task() => Some((*agent_id, t.as_str())),
            _ => None,
        })
        .collect();
    let own_turn_ends = match inference {
        // No run deletes a durable child, so its turn's end is the end a run
        // sees, as it is for a child its own turn end ends.
        ChildEndInference::Durable | ChildEndInference::OwnTurnEnd => true,
        ChildEndInference::None | ChildEndInference::TaskDrain | ChildEndInference::AnyTaskEnd => {
            false
        }
    };
    // The reducer's untracked site (`Reducer::end_item`): an end naming no call
    // while an id-less Task stands.
    let mut standing = BTreeSet::new();
    let mut untracked_ends = BTreeSet::new();
    for e in events {
        match e {
            AgentEvent::ToolUseStart {
                agent_id,
                tool_use_id: None,
                detail: Some(d),
                ..
            } if d.is_task() => {
                standing.insert(*agent_id);
            }
            AgentEvent::ToolUseStart { agent_id, .. } => {
                standing.remove(agent_id);
            }
            AgentEvent::ToolUseEnd {
                agent_id,
                tool_use_id: None,
            }
            | AgentEvent::TurnEnd { agent_id, .. } => {
                untracked_ends.extend(standing.take(agent_id));
            }
            AgentEvent::ToolUseEnd { agent_id, .. } => {
                standing.remove(agent_id);
            }
            _ => {}
        }
    }
    // The reducer's `Reducer::end_dispatched`: the end of the call that ran a
    // child, unless a `ParentLink` says it is not its end. Order-free,
    // where the reducer and `merge::calls_after_child_end` read that word only
    // ahead of the end: `events` are the hook payloads and then each
    // transcript, so a word a transcript states after a hook's end may have come
    // first.
    let ran_on = |child: AgentId, parent: AgentId| {
        events.iter().any(|e| {
            matches!(e, AgentEvent::ParentLink { agent_id, parent_id }
                if *agent_id == child && *parent_id == parent)
        })
    };
    let dispatched = |child: AgentId, parent: AgentId, call: &str| {
        !ran_on(child, parent)
            && events.iter().any(|e| {
                matches!(e, AgentEvent::Dispatched { agent_id, parent_id, tool_use_id }
                    if *agent_id == child && *parent_id == parent && tool_use_id == call)
            })
    };
    let ended = |child: AgentId, parent: AgentId| {
        (inference.dispatch_end_ends_child(false) && untracked_ends.contains(&parent))
            || events.iter().any(|e| match e {
                AgentEvent::SessionEnd { agent_id, .. } => *agent_id == child,
                AgentEvent::ToolUseEnd {
                    agent_id,
                    tool_use_id: Some(t),
                } if dispatched(child, *agent_id, t) => true,
                // The reducer's b1 cascade walks a drained Task's subtree out.
                AgentEvent::ToolUseEnd {
                    agent_id,
                    tool_use_id: Some(t),
                } if inference.dispatch_end_ends_child(true) => {
                    *agent_id == parent && tasks.contains(&(parent, t.as_str()))
                }
                AgentEvent::TurnEnd { agent_id, .. } if own_turn_ends => *agent_id == child,
                _ => false,
            })
    };
    if children.is_empty() {
        findings.push((Label::Fail, "no session started as another's child".into()));
    } else if !children.iter().all(|&(child, parent)| ended(child, parent)) {
        findings.push((Label::Fail, "the child session never ended".into()));
    }
    if child_start == ChildStart::Called
        && !children
            .iter()
            .all(|&(_, parent)| reaches.contains(&(parent, Reach::Delegating)))
    {
        findings.push((Label::Fail, "the parent never went Delegating".into()));
    }
    children
}

fn subagent(
    events: &[AgentEvent],
    reaches: &[(AgentId, Reach)],
    inference: ChildEndInference,
    child_start: ChildStart,
    findings: &mut Vec<(Label, String)>,
) {
    let children = delegated(events, reaches, inference, child_start, findings);
    // A call shown on both is the child's work on the parent's sprite (#1701).
    let calls = |id: AgentId| -> BTreeSet<&str> {
        events
            .iter()
            .filter_map(|e| match e {
                AgentEvent::ToolUseStart {
                    agent_id,
                    tool_use_id: Some(t),
                    ..
                } if *agent_id == id => Some(t.as_str()),
                _ => None,
            })
            .collect()
    };
    if children
        .iter()
        .any(|&(child, parent)| !calls(child).is_disjoint(&calls(parent)))
    {
        findings.push((
            Label::Fail,
            "the parent showed a tool of the child's".into(),
        ));
    }
    let works = |id: AgentId| {
        events.iter().any(|e| {
            matches!(e, AgentEvent::ToolUseStart { agent_id, detail, .. }
                if *agent_id == id && !detail.as_ref().is_some_and(|d| d.is_task()))
        })
    };
    if !children.iter().all(|&(child, _)| works(child)) {
        findings.push((
            Label::Fail,
            "a child's tool never landed on the child".into(),
        ));
    }
    // Per slot: a parent's own tool going Running proves nothing of its child.
    if !children
        .iter()
        .all(|&(child, _)| reaches.contains(&(child, Reach::Running)))
    {
        findings.push((Label::Fail, "the child's tool never went Running".into()));
    }
}

/// A child's child registers under it, not beside it.
fn nested(events: &[AgentEvent], findings: &mut Vec<(Label, String)>) {
    let children = children_of(events);
    let is_child = |id: AgentId| children.iter().any(|&(child, _)| child == id);
    if !children.iter().any(|&(_, parent)| is_child(parent)) {
        findings.push((
            Label::Fail,
            "no child registered under another child".into(),
        ));
    }
}

/// A child that ends early, by its model's error or the user's cancel: it
/// ends, and so does its parent's turn or session. A child's failure is the
/// script's to show: the parent's reply matches only its error
/// (`a_child_error_script_errs_the_childs_request_and_answers_only_its_error`).
fn child_ended_early(
    events: &[AgentEvent],
    reaches: &[(AgentId, Reach)],
    inference: ChildEndInference,
    findings: &mut Vec<(Label, String)>,
) {
    // Its turn's end, or its session's where the end of a headless run is
    // the session's own (copilot's plain `-p` writes no `session.task_complete`).
    let ended = |parent: AgentId| {
        events.iter().any(|e| match e {
            AgentEvent::TurnEnd { agent_id, .. } | AgentEvent::SessionEnd { agent_id, .. } => {
                *agent_id == parent
            }
            _ => false,
        })
    };
    if !delegated(events, reaches, inference, ChildStart::Called, findings)
        .iter()
        .all(|&(_, parent)| ended(parent))
    {
        findings.push((
            Label::Fail,
            "the parent's turn or session never ended".into(),
        ));
    }
}

/// The first session to start ends, and another starts as a root; one process
/// runs the scenario, so its pid is not judged.
fn succession(events: &[AgentEvent], findings: &mut Vec<(Label, String)>) {
    let mut starts = events.iter().filter_map(|e| match e {
        AgentEvent::SessionStart {
            agent_id,
            parent_id,
            ..
        } => Some((*agent_id, *parent_id)),
        _ => None,
    });
    // No start at all is `started_in`'s finding.
    let Some((first, _)) = starts.next() else {
        return;
    };
    match starts.find(|(id, _)| *id != first) {
        None => findings.push((Label::Fail, "no session succeeded the first".into())),
        Some((_, Some(_))) => {
            findings.push((Label::Fail, "the successor started as a child".into()))
        }
        Some((_, None)) => {}
    }
    if !events
        .iter()
        .any(|e| matches!(e, AgentEvent::SessionEnd { agent_id, .. } if *agent_id == first))
    {
        findings.push((
            Label::Fail,
            "the session switched away from never ended".into(),
        ));
    }
}

fn switched(events: &[AgentEvent], findings: &mut Vec<(Label, String)>) {
    let named: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::ModelHint { model, .. }
            | AgentEvent::ModelInfo {
                model: Some(model), ..
            } => Some(model.as_str()),
            _ => None,
        })
        .collect();
    if !named.windows(2).any(|w| w[0] != w[1]) {
        findings.push((
            Label::Fail,
            "the session never named a model, then a different one".into(),
        ));
    }
}

/// The scene a headless pixtuoid painted, and every drift breadcrumb it logged.
/// An agent whose label starts with `who`, or any agent where `who` is `None`,
/// must be seen in the `shown` state its shape is about, and every agent, a child
/// under its own label included, gone once the run's last step exited: every profiled CLI's
/// clean exit, or its server's stop, ends its sprites, whether by an end event, a
/// drain or a process's death, so one left standing is a session pixtuoid lost
/// track of. `owed` is how many times the scene must show one rise into `shown`.
fn judge_scene(
    scene: &str,
    who: Option<&str>,
    shown: &str,
    owed: usize,
    findings: &mut Vec<(Label, String)>,
) {
    let frames = agent_rosters(scene);
    let mut rises = 0;
    let mut was = false;
    for f in &frames {
        let now = holds(f, who.unwrap_or_default(), shown);
        rises += usize::from(now && !was);
        was = now;
    }
    let agent = who.map_or("an agent".to_owned(), |who| format!("a {who} agent"));
    if rises == 0 {
        findings.push((
            Label::Fail,
            format!("the scene never showed {agent} {shown}"),
        ));
    } else if rises < owed {
        findings.push((
            Label::Fail,
            format!("the scene showed {agent} {shown} {rises} time(s), short of {owed}"),
        ));
    }
    if frames.last().is_some_and(|last| !last.starts_with(']')) {
        findings.push((
            Label::Fail,
            "an agent was still in the scene after the CLI exited".into(),
        ));
    }
    breadcrumbs(scene, findings);
}

/// A TUI turn whose shape answers no dialog raises none, so none of its agents
/// waits on the user. A headless one's may, until its CLI refuses the request
/// for want of a user (codex's `custom-tool`).
fn asks_nobody(scenario: &Scenario, scene: &str, findings: &mut Vec<(Label, String)>) {
    let raises_none = matches!(scenario.surface, Surface::Tui { .. }) && !scenario.shape.gates();
    let waits = |roster: &&str| holds(roster, "", Shape::Permission.shown());
    if raises_none && agent_rosters(scene).iter().any(waits) {
        findings.push((
            Label::Fail,
            "an agent waited on the user in a turn that asks nobody".into(),
        ));
    }
}

/// The presence a daemon's turn of `shape` settles to, where presence can show
/// one.
pub(super) fn settled(shape: Shape) -> Option<&'static str> {
    match shape {
        Shape::ToolRun => Some("idle"),
        // `TurnFailed` latches it (`crate::source::daemon`).
        Shape::ModelError => Some("degraded"),
        Shape::Permission
        | Shape::ChildPermission
        | Shape::Subagent
        | Shape::NestedSubagent
        | Shape::Fleet
        | Shape::ChildError
        | Shape::Succession
        | Shape::Cancel
        | Shape::ChildCancel
        | Shape::ModelSwitch => None,
    }
}

/// A daemon's turn on the scene: its mascot running, then `settled` once the turn
/// ended, and down or gone once the daemon stopped.
fn judge_presence(p: &Profile, scene: &str, settled: &str, findings: &mut Vec<(Label, String)>) {
    let mascot = format!("{}@", p.source);
    let frames = rosters(scene, "daemons");
    match frames.iter().position(|f| holds(f, &mascot, "running")) {
        None => findings.push((
            Label::Fail,
            format!("the scene never showed a {mascot} daemon running"),
        )),
        Some(at) if !frames[at..].iter().any(|f| holds(f, &mascot, settled)) => findings.push((
            Label::Fail,
            format!("the {mascot} daemon never settled {settled} after its turn"),
        )),
        Some(_) => {}
    }
    let up = |last: &&str| last.contains(&mascot) && !holds(last, &mascot, "down");
    if frames.last().is_some_and(up) {
        findings.push((
            Label::Fail,
            "a daemon was still up in the scene after it stopped".into(),
        ));
    }
    breadcrumbs(scene, findings);
}

/// Each line's agents roster, in the scene's order.
pub(super) fn agent_rosters(scene: &str) -> Vec<&str> {
    rosters(scene, "agents")
}

/// Each line's `key=[…]` roster, in the scene's order.
fn rosters<'a>(scene: &'a str, key: &str) -> Vec<&'a str> {
    let key = format!("{key}=[");
    scene
        .lines()
        .filter_map(|l| l.split_once(key.as_str()).map(|(_, roster)| roster))
        .collect()
}

/// Whether `roster` holds an entry of `who`'s in `state`.
pub(super) fn holds(roster: &str, who: &str, state: &str) -> bool {
    let state = format!(":{state}");
    roster
        .split(", ")
        .any(|e| e.starts_with(who) && e.contains(&state))
}

/// Each drift breadcrumb pixtuoid logged while rendering the run.
fn breadcrumbs(scene: &str, findings: &mut Vec<(Label, String)>) {
    for line in scene.lines().filter(|l| l.contains(BREADCRUMB_TARGET)) {
        findings.push((Label::Fail, format!("drift breadcrumb: {}", line.trim())));
    }
}

/// A run's hook payloads: the shim's own output, so wire bytes.
fn hook_lines(source: &str, dir: &Path) -> std::io::Result<Vec<WireLine>> {
    let file = dir.join(HOOK_PAYLOADS);
    match std::fs::read_to_string(&file) {
        Ok(text) => Ok(
            (crate::harness::wire_units(source, &file, &text).into_iter())
                .map(|unit| WireLine::unchecked(unit.to_owned()))
                .collect(),
        ),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

/// macOS's `/tmp` is `/private/tmp`, and a CLI may report either: omp drops
/// the `/private` (`packages/utils/src/dirs.ts:144-155`, `:228` at
/// `v18.12.1`). A recording is judged on hosts where neither spelling exists,
/// so the alias folds by name, not through the filesystem.
fn canonical(p: &Path) -> PathBuf {
    const PRIVATE_TMP: &str = "/private/tmp";
    const TMP: &str = "/tmp";
    let real = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    match real.strip_prefix(PRIVATE_TMP) {
        Ok(rest) => Path::new(TMP).join(rest),
        Err(_) => real,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::hermetic::PROFILES;
    use crate::harness::{CaptureRecord, ProcessExit, ServerStop, capture_workspace_tail};
    use crate::source::decoder::{FORWARDED_AT_STAMP, generic_tool_detail};

    /// A run directory built from a committed recording of `source`'s tool run,
    /// judged as if the tier had just produced it.
    fn run_from(source: &str, scenario_dir: &str, scene: &str) -> tempfile::TempDir {
        let src = crate::harness::fixtures_dir(&crate::harness::sources_root(), source)
            .join(scenario_dir);
        run_of(&src, source, "tool-run", scene)
    }

    /// A run directory built from the recording `source`'s scenario `name`
    /// writes, judged as that scenario's run.
    fn recorded(source: &str, name: &str, scene: &str) -> tempfile::TempDir {
        let scenario = profile(source)
            .and_then(|p| p.scenario(name))
            .expect("a profiled scenario");
        let src = crate::harness::sources_root().join(scenario.fixture(source));
        let d = run_of(&src, source, name, scene);
        if scenario.headless_second().is_some() {
            write_manifest(d.path(), source, |m| {
                m.scenario = name.into();
                m.capture.second_turn = Some(crate::harness::SecondTurn {
                    end: ProcessExit::Exited(0),
                });
            });
        }
        d
    }

    fn run_of(src: &Path, source: &str, scenario: &str, scene: &str) -> tempfile::TempDir {
        let d = tempfile::tempdir().expect("tempdir");
        for f in crate::harness::capture_files_under(source, src) {
            let to = d.path().join(f.strip_prefix(src).expect("under"));
            std::fs::create_dir_all(to.parent().expect("parent")).expect("mkdir");
            std::fs::copy(&f, &to).expect("copy");
        }
        write_manifest(d.path(), source, |m| m.scenario = scenario.into());
        std::fs::write(d.path().join(SCENE_LOG), scene).expect("scene");
        d
    }

    fn write_manifest(dir: &Path, source: &str, edit: impl FnOnce(&mut Manifest)) {
        std::fs::write(
            dir.join(MANIFEST),
            serde_json::to_string(&manifest(source, edit)).expect("json"),
        )
        .expect("write");
    }

    fn manifest(source: &str, edit: impl FnOnce(&mut Manifest)) -> Manifest {
        let mut m = Manifest {
            source: source.into(),
            scenario: "tool-run".into(),
            capture: CaptureRecord {
                // A recording holds this one or macOS's `/private` name for it,
                // which [`canonical`] folds into it.
                workspace: Path::new("/tmp").join(capture_workspace_tail()),
                cli: "test".into(),
                version: "test".into(),
                end: ProcessExit::Exited(0),
                give_up_reason: None,
                incomplete: None,
                second_turn: None,
                server_stop: profile(source)
                    .and_then(|p| p.server_stop)
                    .map(|_| ServerStop {
                        exit: ProcessExit::Exited(0),
                        outlived: Vec::new(),
                    }),
                note_survived: true,
            },
            aimock: "test".into(),
            requests: 2,
            unmatched: 0,
            results_seen: 1,
        };
        edit(&mut m);
        m
    }

    /// Rewrite the hook lines through `f`, which may reorder them.
    fn reorder_hooks(dir: &Path, f: impl FnOnce(&mut Vec<Value>)) {
        let path = dir.join(HOOK_PAYLOADS);
        let mut lines: Vec<Value> = std::fs::read_to_string(&path)
            .expect("read")
            .lines()
            .map(|l| serde_json::from_str(l).expect("json"))
            .collect();
        f(&mut lines);
        let out: Vec<String> = lines.iter().map(Value::to_string).collect();
        std::fs::write(&path, out.join("\n") + "\n").expect("write");
    }

    /// Rewrite every hook line; `None` drops it.
    fn edit_hooks(dir: &Path, f: impl FnMut(Value) -> Option<Value>) {
        reorder_hooks(dir, |lines| {
            *lines = std::mem::take(lines).into_iter().filter_map(f).collect();
        });
    }

    /// Keep the transcript lines `keep` admits.
    fn edit_transcripts(dir: &Path, mut keep: impl FnMut(&str) -> bool) {
        for t in jsonl_files_under(dir)
            .into_iter()
            .filter(|f| !is_hook_payloads(f))
        {
            let text = std::fs::read_to_string(&t).expect("read");
            let kept: String = text
                .lines()
                .filter(|l| keep(l))
                .map(|l| format!("{l}\n"))
                .collect();
            std::fs::write(&t, kept).expect("write");
        }
    }

    fn blank_transcripts(dir: &Path) {
        edit_transcripts(dir, |_| false);
    }

    /// A lifecycle run in a fresh directory: `records` as its steps reported,
    /// its silent turn's manifest, and `payloads` hook lines.
    fn lifecycle_run(records: &[StepRecord], payloads: usize) -> tempfile::TempDir {
        let d = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            d.path().join(LIFECYCLE_RECORD),
            serde_json::to_string(records).expect("records"),
        )
        .expect("record");
        write_manifest(d.path(), "codex", |_| {});
        std::fs::write(
            d.path().join(HOOK_PAYLOADS),
            "{\"hook_event_name\":\"Stop\"}\n".repeat(payloads),
        )
        .expect("hooks");
        d
    }

    fn sound() -> Vec<StepRecord> {
        STEPS
            .iter()
            .map(|s| StepRecord {
                step: *s,
                outcome: Some(s.outcome().into()),
                message: None,
                health: None,
            })
            .collect()
    }

    #[test]
    fn a_sound_lifecycle_passes() {
        let d = lifecycle_run(&sound(), 0);
        let v = verify_lifecycle(d.path()).expect("verify");
        assert_eq!(v.label(), Label::Pass, "{:?}", v.findings());
    }

    #[test]
    fn a_hook_after_the_last_uninstall_fails() {
        let d = lifecycle_run(&sound(), 2);
        let v = verify_lifecycle(d.path()).expect("verify");
        assert!(
            has(&v, Label::Fail, "2 hook payloads arrived"),
            "{:?}",
            v.findings()
        );
    }

    #[test]
    fn a_failed_step_or_an_unsound_install_fails() {
        let mut records = sound();
        records[1].outcome = Some("failed".into());
        records[1].message = Some("codex plugin remove: unknown command".into());
        records[2].health = Some("install broken: the plugin is not installed".into());
        let d = lifecycle_run(&records, 0);
        let v = verify_lifecycle(d.path()).expect("verify");
        assert!(
            has(&v, Label::Fail, "disconnect (step 2) reported failed"),
            "{:?}",
            v.findings()
        );
        assert!(
            has(&v, Label::Fail, "connect (step 3) left the install unsound"),
            "{:?}",
            v.findings()
        );
    }

    #[test]
    fn a_turn_that_never_ran_or_could_not_complete_proves_no_silence() {
        let d = lifecycle_run(&sound(), 0);
        std::fs::remove_file(d.path().join(MANIFEST)).expect("rm");
        let v = verify_lifecycle(d.path()).expect("verify");
        assert!(has(&v, Label::Blocked, "did not run"), "{:?}", v.findings());
        let d = lifecycle_run(&sound(), 0);
        write_manifest(d.path(), "codex", |m| {
            m.capture.end = ProcessExit::Exited(1)
        });
        let v = verify_lifecycle(d.path()).expect("verify");
        assert!(
            has(&v, Label::Fail, "did not complete"),
            "{:?}",
            v.findings()
        );
    }

    #[test]
    fn a_step_that_left_no_record_fails() {
        let d = lifecycle_run(&sound()[..2], 0);
        let v = verify_lifecycle(d.path()).expect("verify");
        assert!(
            has(&v, Label::Fail, "step 3 (connect) left no record"),
            "{:?}",
            v.findings()
        );
    }

    /// Each step's outcome is a token the published `--json` contract lists,
    /// the copy of it this side of the crate boundary.
    #[test]
    fn every_step_outcome_is_a_contract_token() {
        let schema: Value = serde_json::from_str(
            &std::fs::read_to_string(
                crate::harness::hermetic::bump::repo_root()
                    .join("integrations/raycast/contract/outcome-row.schema.json"),
            )
            .expect("the contract reads"),
        )
        .expect("the contract parses");
        let tokens = &schema["$defs"]["WireOutcome"]["enum"];
        for s in STEPS {
            assert!(
                tokens
                    .as_array()
                    .is_some_and(|t| t.iter().any(|v| v == s.outcome())),
                "{} is no contract token: {tokens}",
                s.outcome()
            );
        }
    }

    fn has(v: &Verdict, label: Label, text: &str) -> bool {
        v.findings()
            .iter()
            .any(|f| f.0 == label && f.1.contains(text))
    }

    const CX_SCENE: &str = "agents=[cx\u{b7}proj@0:running(Bash: cat NOTE.txt)]\n\
                            agents=[cx\u{b7}proj@0:idle]\nagents=[] daemons=[]\n";
    const CX_DELEGATE_SCENE: &str = "agents=[cx\u{b7}proj@0:running(Delegating), \
                                     cx\u{b7}proj@1:running(Bash: cat NOTE.txt)]\n\
                                     agents=[] daemons=[]\n";
    const OC_DELEGATE_SCENE: &str = "agents=[oc\u{b7}proj@0:running(Delegating), \
                                     oc\u{b7}proj@1:running(read)]\n\
                                     agents=[] daemons=[]\n";
    const CC_SCENE: &str =
        "agents=[cc\u{b7}proj@0:running(Read: NOTE.txt)]\nagents=[] daemons=[]\n";
    const CC_REQUIRES_ACTION_SCENE: &str =
        "agents=[cc\u{b7}proj@0:requires_action(permission)]\nagents=[] daemons=[]\n";
    const CX_REQUIRES_ACTION_SCENE: &str =
        "agents=[cx\u{b7}proj@0:requires_action(permission)]\nagents=[] daemons=[]\n";
    const RX_REQUIRES_ACTION_SCENE: &str = "agents=[rx\u{b7}proj@0:requires_action(approval needed: bash rm NOTE.txt)]\n\
                                 agents=[] daemons=[]\n";

    const DS_REQUIRES_ACTION_SCENE: &str =
        "agents=[ds\u{b7}proj@0:requires_action(bash: escalate)]\nagents=[] daemons=[]\n";
    const DS_DELEGATE_SCENE: &str = "agents=[ds\u{b7}proj@0:running(Delegating), \
                                     ds\u{b7}proj@1:running(read)]\nagents=[] daemons=[]\n";
    const CP_SCENE: &str =
        "agents=[cp\u{b7}proj@0:running(view: NOTE.txt)]\nagents=[] daemons=[]\n";
    const CP_AUTOPILOT_SCENE: &str =
        "agents=[cp\u{b7}proj@0:running(task_complete)]\nagents=[] daemons=[]\n";
    const CP_REQUIRES_ACTION_SCENE: &str =
        "agents=[cp\u{b7}proj@0:requires_action(permission: shell)]\nagents=[] daemons=[]\n";
    const CP_DELEGATE_SCENE: &str = "agents=[cp\u{b7}proj@0:running(Delegating), \
                                     reader@1:running(view: NOTE.txt)]\nagents=[] daemons=[]\n";
    const CP_CHILD_ERROR_SCENE: &str = "agents=[cp\u{b7}proj@0:running(Delegating), \
                                        reader@1:idle]\nagents=[] daemons=[]\n";
    const GK_SCENE: &str = "agents=[gk\u{b7}proj@0:running(read_file)]\nagents=[] daemons=[]\n";
    const GK_ERROR_SCENE: &str =
        "agents=[gk\u{b7}proj@0:running(hermetic__probe)]\nagents=[] daemons=[]\n";
    const AG_SCENE: &str =
        "agents=[ag\u{b7}proj@0:running(read_file: NOTE.txt)]\nagents=[] daemons=[]\n";
    const GK_DELEGATE_SCENE: &str = "agents=[gk\u{b7}proj@0:running(Delegating), \
                                     Read the note@1:running(read_file)]\nagents=[] daemons=[]\n";
    const RX_DELEGATE_SCENE: &str = "agents=[rx\u{b7}proj@0:running(Delegating), \
                                     rx\u{b7}proj@1:running(read_file)]\nagents=[] daemons=[]\n";
    const OM_NEW_SCENE: &str = "agents=[om\u{b7}proj@0:idle]\n\
                                agents=[om\u{b7}proj@0:idle, om\u{b7}proj@1:idle]\n\
                                agents=[om\u{b7}proj@1:idle]\nagents=[] daemons=[]\n";

    /// omp's recorded `/new`, which asked the model nothing.
    fn recorded_succession(scene: &str) -> tempfile::TempDir {
        let d = recorded("omp", "new-session", scene);
        write_manifest(d.path(), "omp", |m| {
            m.scenario = "new-session".into();
            m.requests = 0;
            m.results_seen = 0;
        });
        d
    }

    #[test]
    fn a_recorded_omp_succession_passes() {
        let d = recorded_succession(OM_NEW_SCENE);
        let v = verify(d.path()).expect("verify");
        assert_eq!(v.label(), Label::Pass, "{:?}", v.findings());
    }

    /// Claude Code's recorded `/model`, which asked the model nothing.
    fn recorded_model_switch() -> tempfile::TempDir {
        let scene = "agents=[cc\u{b7}proj@0:idle]\nagents=[] daemons=[]\n";
        let d = recorded("claude-code", "model-switch", scene);
        write_manifest(d.path(), "claude-code", |m| {
            m.scenario = "model-switch".into();
            m.requests = 0;
        });
        d
    }

    #[test]
    fn a_recorded_model_switch_passes_and_one_naming_one_model_fails() {
        let d = recorded_model_switch();
        let v = verify(d.path()).expect("verify");
        assert_eq!(v.label(), Label::Pass, "{:?}", v.findings());
        let mut started = None;
        edit_hooks(d.path(), |mut v| {
            match v["hook_event_name"].as_str() {
                Some("SessionStart") => started = Some(v["model"].clone()),
                Some("PostModelSwitch") => v["to_model"] = started.clone().expect("started first"),
                _ => {}
            }
            Some(v)
        });
        let v = verify(d.path()).expect("verify");
        assert_eq!(
            v.findings(),
            [(
                Label::Fail,
                "the session never named a model, then a different one".into()
            )]
        );
    }

    #[test]
    fn a_succession_that_could_not_run_is_blocked_without_blaming_the_model() {
        let d = recorded_succession(OM_NEW_SCENE);
        write_manifest(d.path(), "omp", |m| {
            m.scenario = "new-session".into();
            m.requests = 0;
            m.capture.end = ProcessExit::Exited(1);
        });
        let v = verify(d.path()).expect("verify");
        assert!(
            has(&v, Label::Blocked, "did not complete its turn (exit 1)"),
            "{:?}",
            v.findings()
        );
        assert!(
            !v.findings().iter().any(|f| f.1.contains("model")),
            "{:?}",
            v.findings()
        );
    }

    #[test]
    fn a_recorded_succession_cut_before_its_switch_fails() {
        // Killed before the command ran, or quit before it: one session, its
        // successor's transcript never written.
        for quit_first in [false, true] {
            let d = recorded_succession("agents=[om\u{b7}proj@0:idle]\nagents=[] daemons=[]\n");
            let mut first = None;
            edit_hooks(d.path(), |mut v| match v["type"].as_str() {
                Some("session_start") => {
                    first = Some(v["sessionFile"].clone());
                    Some(v)
                }
                Some("session_shutdown") if quit_first => {
                    v["sessionFile"] = first.clone().expect("started first");
                    Some(v)
                }
                _ => None,
            });
            blank_transcripts(d.path());
            let v = verify(d.path()).expect("verify");
            assert!(
                has(&v, Label::Fail, "no session succeeded"),
                "{quit_first}: {:?}",
                v.findings()
            );
        }
    }

    #[test]
    fn a_recorded_dsh_permission_run_passes() {
        let d = recorded("dsh", "permission", DS_REQUIRES_ACTION_SCENE);
        let v = verify(d.path()).expect("verify");
        assert_eq!(v.label(), Label::Pass, "{:?}", v.findings());
    }

    #[test]
    fn a_permission_run_that_never_waits_fails() {
        let d = recorded("dsh", "permission", DS_REQUIRES_ACTION_SCENE);
        edit_hooks(d.path(), |v| (v["type"] != "approval_asked").then_some(v));
        let v = verify(d.path()).expect("verify");
        assert!(
            has(&v, Label::Fail, "never went RequiresAction"),
            "{:?}",
            v.findings()
        );
    }

    #[test]
    fn a_gated_call_left_open_after_its_answer_fails() {
        // Hermes's request names no call: only its start does.
        for (source, field, end) in [
            ("dsh", "type", "tool_result"),
            ("hermes", "hook_event_name", "post_tool_call"),
        ] {
            let d = recorded(source, "permission", "agents=[] daemons=[]\n");
            edit_hooks(d.path(), |v| (v[field] != end).then_some(v));
            let v = verify(d.path()).expect("verify");
            assert!(
                has(&v, Label::Fail, "never ended"),
                "{source}: {:?}",
                v.findings()
            );
        }
    }

    #[test]
    fn a_hook_turn_end_that_arrives_before_the_answer_excuses_no_open_call() {
        let d = recorded("dsh", "permission", "agents=[] daemons=[]\n");
        reorder_hooks(d.path(), |lines| {
            lines.retain(|v| v["type"] != "tool_result");
            let at = |lines: &[Value], kind| lines.iter().position(|v| v["type"] == kind);
            let turn_end = lines.remove(at(lines, "turn_end").expect("a turn's end"));
            let answer = at(lines, "approval_decided").expect("an answer");
            lines.insert(answer, turn_end);
        });
        let v = verify(d.path()).expect("verify");
        assert!(has(&v, Label::Fail, "never ended"), "{:?}", v.findings());
    }

    #[test]
    fn every_recorded_gated_run_ends_its_calls() {
        for p in PROFILES {
            for s in p.scenarios.iter().filter(|s| s.shape.gates()) {
                let d = recorded(p.source, s.name, "agents=[] daemons=[]\n");
                let v = verify(d.path()).expect("verify");
                assert!(
                    !has(&v, Label::Fail, "never ended"),
                    "{}/{}: {:?}",
                    p.source,
                    s.name,
                    v.findings()
                );
            }
        }
    }

    #[test]
    fn a_permission_scene_that_never_shows_the_wait_fails() {
        let d = recorded(
            "dsh",
            "permission",
            "agents=[ds\u{b7}proj@0:running(bash)]\n",
        );
        let v = verify(d.path()).expect("verify");
        assert!(
            has(&v, Label::Fail, "agent requires_action"),
            "{:?}",
            v.findings()
        );
    }

    const OM_RE_ASK_SCENE: &str = "agents=[om\u{b7}proj@0:requires_action(bash)]\n\
                                   agents=[om\u{b7}proj@0:running(bash: apply_patch)]\n\
                                   agents=[om\u{b7}proj@0:requires_action(edit)]\n\
                                   agents=[om\u{b7}proj@0:idle]\nagents=[] daemons=[]\n";

    #[test]
    fn a_recorded_omp_re_ask_run_passes() {
        let d = recorded("omp", "re-ask", OM_RE_ASK_SCENE);
        let v = verify(d.path()).expect("verify");
        assert_eq!(v.label(), Label::Pass, "{:?}", v.findings());
    }

    /// Each dialog a TUI row lists is a wait, which the capture and the
    /// scene each show.
    #[test]
    fn a_re_ask_that_waits_once_fails() {
        let d = recorded("omp", "re-ask", OM_RE_ASK_SCENE);
        let mut requests = 0;
        edit_transcripts(d.path(), |l| {
            requests += usize::from(l.contains("tool_approval_requested"));
            !(l.contains("tool_approval_requested") && requests == 2)
        });
        let v = verify(d.path()).expect("verify");
        assert!(
            has(&v, Label::Fail, "went RequiresAction 1 time"),
            "{:?}",
            v.findings()
        );
        let d = recorded(
            "omp",
            "re-ask",
            "agents=[om\u{b7}proj@0:requires_action(bash)]\n\
             agents=[om\u{b7}proj@0:running(bash: apply_patch)]\n\
             agents=[om\u{b7}proj@0:idle]\nagents=[] daemons=[]\n",
        );
        let v = verify(d.path()).expect("verify");
        assert!(
            has(&v, Label::Fail, "requires_action 1 time"),
            "{:?}",
            v.findings()
        );
    }

    /// The child waits under its own label, whenever that reaches it.
    #[test]
    fn a_childs_wait_is_its_own_and_no_one_elses() {
        let scene = "agents=[cc\u{b7}proj@0:running(Delegating), \
                     general-purpose@1:requires_action(permission)]\n\
                     agents=[] daemons=[]\n";
        let asks = |v: &Value| v["hook_event_name"] == "PermissionRequest";
        for (case, finding) in [
            ("the child's", None),
            ("its parent's in its place", Some("the child never waited")),
            ("its parent's too", Some("beside the child")),
        ] {
            let d = recorded("claude-code", "subagent-permission", scene);
            reorder_hooks(d.path(), |lines| {
                let at = lines.iter().position(asks).expect("the child's request");
                let mut parents = lines[at].clone();
                parents["session_id"] = lines[0]["session_id"].clone();
                parents.as_object_mut().expect("a hook").remove("agent_id");
                match case {
                    "its parent's in its place" => lines[at] = parents,
                    "its parent's too" => lines.insert(at, parents),
                    _ => {}
                }
            });
            let v = verify(d.path()).expect("verify");
            match finding {
                None => assert_eq!(v.label(), Label::Pass, "{:?}", v.findings()),
                Some(f) => assert!(has(&v, Label::Fail, f), "{case}: {:?}", v.findings()),
            }
        }
    }

    #[test]
    fn a_child_whose_wait_the_scene_never_shows_fails() {
        let scene = "agents=[cc\u{b7}proj@0:running(Delegating), \
                     general-purpose@1:running(Bash)]\nagents=[] daemons=[]\n";
        let d = recorded("claude-code", "subagent-permission", scene);
        let v = verify(d.path()).expect("verify");
        assert!(
            has(&v, Label::Fail, "never showed an agent requires_action"),
            "{:?}",
            v.findings()
        );
    }

    #[test]
    fn a_recorded_codex_tui_permission_run_passes() {
        let d = recorded("codex", "permission", CX_REQUIRES_ACTION_SCENE);
        let v = verify(d.path()).expect("verify");
        assert_eq!(v.label(), Label::Pass, "{:?}", v.findings());
    }

    /// Only the scene judges it: each transport is driven alone, and the hooks
    /// raise the request that the rollout's `Resolution::Reviewer` drops.
    #[test]
    fn a_tui_turn_that_raises_no_dialog_fails_on_an_agent_that_waits() {
        let asked = CX_SCENE.replacen("idle", "requires_action(permission)", 1);
        for (name, scene, label) in [
            ("auto-review", CX_SCENE, Label::Pass),
            ("auto-review", &asked, Label::Fail),
            // Headless, its CLI refuses the question it raised.
            ("ask-refused", &asked, Label::Pass),
        ] {
            let d = recorded("codex", name, scene);
            let v = verify(d.path()).expect("verify");
            assert_eq!(v.label(), label, "{name}: {:?}", v.findings());
        }
    }

    #[test]
    fn a_refused_call_that_never_started_ends_with_its_turn() {
        let d = recorded("reasonix", "permission", RX_REQUIRES_ACTION_SCENE);
        let v = verify(d.path()).expect("verify");
        assert_eq!(v.label(), Label::Pass, "{:?}", v.findings());
        edit_hooks(d.path(), |v| (v["event"] != "Stop").then_some(v));
        let v = verify(d.path()).expect("verify");
        assert!(has(&v, Label::Fail, "never ended"), "{:?}", v.findings());
        let d = recorded("reasonix", "permission", RX_REQUIRES_ACTION_SCENE);
        reorder_hooks(d.path(), |lines| {
            let at = lines
                .iter()
                .position(|v| v["event"] == "PermissionRequest")
                .expect("the gate's request");
            let mut started = lines[at].clone();
            started["event"] = "PreToolUse".into();
            lines.insert(at, started);
        });
        let v = verify(d.path()).expect("verify");
        assert!(
            has(&v, Label::Fail, "never ended"),
            "a call that started is held to its own end: {:?}",
            v.findings()
        );
    }

    #[test]
    fn a_guardian_that_reads_before_the_wait_passes_while_the_read_ends() {
        let d = recorded("reasonix", "permission", RX_REQUIRES_ACTION_SCENE);
        let v = verify(d.path()).expect("verify");
        assert_eq!(v.label(), Label::Pass, "{:?}", v.findings());
        edit_hooks(d.path(), |v| {
            let guardian = v["sessionId"]
                .as_str()
                .is_some_and(|s| s.ends_with(":guardian"));
            (!(guardian && v["event"] == "PostToolUse")).then_some(v)
        });
        let v = verify(d.path()).expect("verify");
        assert!(
            has(&v, Label::Fail, "never ended"),
            "a read before the wait is held to its own end: {:?}",
            v.findings()
        );
    }

    #[test]
    fn an_orphaned_id_bearing_end_cannot_mask_an_idless_calls_missing_end() {
        let agent_id = AgentId::from_parts("reasonix", "p");
        let end = |tool_use_id: Option<&str>| AgentEvent::ToolUseEnd {
            agent_id,
            tool_use_id: tool_use_id.map(Into::into),
        };
        let events = |read_ends_as: Option<&str>| {
            vec![
                AgentEvent::ToolUseStart {
                    agent_id,
                    tool_use_id: None,
                    detail: None,
                    copy_id: None,
                },
                end(read_ends_as),
                AgentEvent::user_action_request(
                    agent_id,
                    Some("approval".into()),
                    crate::source::RequestKeys::default(),
                ),
                AgentEvent::turn_end(agent_id),
            ]
        };
        let judged = |read_ends_as| {
            let mut findings = Vec::new();
            permission(
                &events(read_ends_as),
                &BTreeSet::new(),
                1,
                1,
                true,
                &mut findings,
            );
            findings
        };
        assert!(judged(None).is_empty(), "the start and the turn each ended");
        assert!(
            judged(Some("orphan"))
                .iter()
                .any(|f| f.1.contains("never ended")),
            "an End naming a call no Start opened stands in for the start's"
        );
    }

    #[test]
    fn only_a_turn_that_ends_before_the_answer_excuses_its_open_call() {
        let agent_id = AgentId::from_parts("copilot", "p");
        let start = AgentEvent::ToolUseStart {
            agent_id,
            tool_use_id: Some("call".into()),
            detail: None,
            copy_id: None,
        };
        let request = AgentEvent::user_action_request(
            agent_id,
            Some("approval".into()),
            crate::source::RequestKeys {
                parent_tool_use_id: Some("call".into()),
                ..crate::source::RequestKeys::ended_by(Some("question"))
            },
        );
        let answer = AgentEvent::ToolUseEnd {
            agent_id,
            tool_use_id: Some("question".into()),
        };
        let turn = AgentEvent::turn_end(agent_id);
        let judged = |events: [&AgentEvent; 4]| {
            let events = events.map(Clone::clone);
            let cut_off = calls_cut_off(&events).into_iter().collect();
            let mut findings = Vec::new();
            permission(&events, &cut_off, 1, 1, true, &mut findings);
            findings
        };
        assert!(judged([&start, &request, &turn, &answer]).is_empty());
        for (events, why) in [
            (
                [&start, &request, &answer, &turn],
                "the answer let the call run, so it owes an end of its own",
            ),
            (
                [&turn, &start, &request, &answer],
                "an earlier turn's end took nothing of this one along",
            ),
        ] {
            assert!(
                (judged(events).iter()).any(|f| f.1.contains("never ended")),
                "{why}"
            );
        }
    }

    #[test]
    fn the_turns_end_is_counted_apart_from_the_calls_ends() {
        let agent_id = AgentId::from_parts("reasonix", "p");
        let start = AgentEvent::ToolUseStart {
            agent_id,
            tool_use_id: None,
            detail: None,
            copy_id: None,
        };
        let end = AgentEvent::ToolUseEnd {
            agent_id,
            tool_use_id: None,
        };
        let wait = AgentEvent::user_action_request(
            agent_id,
            Some("approval".into()),
            crate::source::RequestKeys::default(),
        );
        let turn = AgentEvent::turn_end(agent_id);
        let judged = |events: Vec<AgentEvent>| {
            let mut findings = Vec::new();
            permission(&events, &BTreeSet::new(), 1, 1, true, &mut findings);
            findings
        };
        let lost_turn = vec![start.clone(), end.clone(), end.clone(), wait.clone()];
        let control = vec![start, end, wait, turn.clone()];
        assert!(judged(control.clone()).is_empty());
        let mut two_turns = control;
        two_turns.push(turn);
        for (events, why) in [
            (lost_turn, "a surplus End stands in for a lost turn's end"),
            (two_turns, "the run's one turn ends once"),
        ] {
            assert!(
                judged(events).iter().any(|f| f.1.contains("never ended")),
                "{why}"
            );
        }
    }

    #[test]
    fn an_end_no_call_owns_fails() {
        let d = recorded("reasonix", "permission", RX_REQUIRES_ACTION_SCENE);
        reorder_hooks(d.path(), |lines| {
            let end = lines
                .iter()
                .position(|v| v["event"] == "PostToolUse")
                .expect("the guardian's read ended");
            let again = lines[end].clone();
            lines.insert(end, again);
        });
        let v = verify(d.path()).expect("verify");
        assert!(
            has(&v, Label::Fail, "never ended"),
            "ids are absent, so a surplus End could stand in for an unended call: {:?}",
            v.findings()
        );
    }

    #[test]
    fn a_refused_call_that_took_the_note_with_it_fails() {
        let d = recorded("dsh", "permission", DS_REQUIRES_ACTION_SCENE);
        write_manifest(d.path(), "dsh", |m| {
            m.scenario = "permission".into();
            m.capture.note_survived = false;
        });
        let v = verify(d.path()).expect("verify");
        assert!(
            has(&v, Label::Fail, "the note is gone"),
            "{:?}",
            v.findings()
        );
    }

    #[test]
    fn a_recorded_claude_code_tui_permission_run_passes() {
        let d = recorded("claude-code", "permission", CC_REQUIRES_ACTION_SCENE);
        let v = verify(d.path()).expect("verify");
        assert_eq!(v.label(), Label::Pass, "{:?}", v.findings());
    }

    #[test]
    fn a_wait_naming_no_call_fails_when_a_started_tool_never_ends() {
        let d = recorded("claude-code", "permission", CC_REQUIRES_ACTION_SCENE);
        edit_transcripts(d.path(), |line| !line.contains("tool_result"));
        let v = verify(d.path()).expect("verify");
        assert!(
            has(&v, Label::Fail, "the slot waited on never ended"),
            "{:?}",
            v.findings()
        );
    }

    #[test]
    fn a_wait_naming_no_call_fails_when_no_tool_started() {
        // Its turn's end would end the wait.
        let d = recorded("claude-code", "permission", CC_REQUIRES_ACTION_SCENE);
        edit_hooks(d.path(), |v| {
            (v["hook_event_name"] != "PreToolUse" && v["hook_event_name"] != "Interrupt")
                .then_some(v)
        });
        edit_transcripts(d.path(), |line| !line.contains("tool_use"));
        let v = verify(d.path()).expect("verify");
        assert!(
            has(&v, Label::Fail, "the slot waited on never ended"),
            "{:?}",
            v.findings()
        );
    }

    #[test]
    fn a_wait_whose_tool_never_ends_fails() {
        let d = recorded("dsh", "permission", DS_REQUIRES_ACTION_SCENE);
        edit_hooks(d.path(), |v| {
            (v["type"] != "tool_result" && v["type"] != "approval_decided").then_some(v)
        });
        let v = verify(d.path()).expect("verify");
        assert!(
            has(&v, Label::Fail, "the slot waited on never ended"),
            "{:?}",
            v.findings()
        );
    }

    /// Its call ended first, so the wait raises nothing, and its tool still
    /// reads as ended.
    #[test]
    fn a_wait_that_lands_after_every_end_of_its_tool_never_waits_and_still_ends() {
        let d = recorded("dsh", "permission", DS_REQUIRES_ACTION_SCENE);
        reorder_hooks(d.path(), |lines| {
            let asked = lines
                .iter()
                .position(|v| v["type"] == "approval_asked")
                .expect("recorded");
            let wait = lines.remove(asked);
            let end = lines
                .iter()
                .position(|v| v["type"] == "session_end")
                .expect("recorded");
            lines.insert(end, wait);
        });
        let v = verify(d.path()).expect("verify");
        assert!(
            has(&v, Label::Fail, "never went RequiresAction")
                && !has(&v, Label::Fail, "waited on never ended"),
            "{:?}",
            v.findings()
        );
    }

    #[test]
    fn a_wait_ended_only_by_another_tool_fails() {
        let d = recorded("dsh", "permission", DS_REQUIRES_ACTION_SCENE);
        edit_hooks(d.path(), |mut v| {
            if v["type"] == "tool_result" {
                v["callId"] = "another-call".into();
            }
            (v["type"] != "approval_decided").then_some(v)
        });
        let v = verify(d.path()).expect("verify");
        assert!(
            has(&v, Label::Fail, "the slot waited on never ended"),
            "{:?}",
            v.findings()
        );
    }

    const CC_DELEGATE_SCENE: &str = "agents=[cc\u{b7}proj@0:running(Delegating), \
        general-purpose@1:running(Read: NOTE.txt)]\nagents=[] daemons=[]\n";

    /// The recorded CC delegation keys the child's tool hooks by `agent_id`;
    /// without it they land on the root while the child's transcript shows
    /// the same call (#1701), and with the transcript gone too the child shows
    /// no tool of its own.
    #[test]
    fn a_childs_tool_on_its_parent_or_on_neither_fails() {
        let clean = recorded("claude-code", "subagent", CC_DELEGATE_SCENE);
        let v = verify(clean.path()).expect("verify");
        assert!(v.findings().is_empty(), "{:?}", v.findings());
        // As a decoder that ignores `agent_id` keys them: on the root's session.
        let mut root = Value::Null;
        let unkeyed = |mut v: Value| {
            if v["hook_event_name"] == "SessionStart" {
                root = v["session_id"].clone();
            } else if v["hook_event_name"] != "SubagentStart" {
                let o = v.as_object_mut().expect("a payload");
                if o.remove("agent_id").is_some() {
                    o.insert("session_id".into(), root.clone());
                }
            }
            Some(v)
        };
        let d = recorded("claude-code", "subagent", CC_DELEGATE_SCENE);
        edit_hooks(d.path(), unkeyed);
        let v = verify(d.path()).expect("verify");
        assert!(
            has(&v, Label::Fail, "parent showed a tool of the child's"),
            "{:?}",
            v.findings()
        );
        for t in jsonl_files_under(d.path()) {
            if t.file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with("agent-"))
            {
                std::fs::write(&t, "").expect("blank the child's transcript");
            }
        }
        let v = verify(d.path()).expect("verify");
        assert!(
            has(&v, Label::Fail, "child's tool never landed on the child"),
            "{:?}",
            v.findings()
        );
    }

    #[test]
    fn a_parent_that_never_delegates_or_a_child_that_never_works_fails() {
        let delegation = |v: &Value| v["type"] == "tool_call" && v["toolName"] == "subagent";
        let d = recorded("dsh", "subagent", DS_DELEGATE_SCENE);
        edit_hooks(d.path(), |v| (!delegation(&v)).then_some(v));
        let v = verify(d.path()).expect("verify");
        assert!(
            has(&v, Label::Fail, "never went Delegating"),
            "{:?}",
            v.findings()
        );
        let d = recorded("dsh", "subagent", DS_DELEGATE_SCENE);
        edit_hooks(d.path(), |v| {
            (v["type"] != "tool_call" || delegation(&v)).then_some(v)
        });
        let v = verify(d.path()).expect("verify");
        assert!(
            has(&v, Label::Fail, "child's tool never went Running"),
            "{:?}",
            v.findings()
        );
    }

    #[test]
    fn a_session_that_names_itself_its_parent_is_no_child() {
        let d = recorded("dsh", "subagent", DS_DELEGATE_SCENE);
        let mut parent = None;
        edit_hooks(d.path(), |mut v| {
            if let Some(p) = v.as_object_mut().and_then(|o| o.remove("parentSession")) {
                parent = Some(p);
            }
            Some(v)
        });
        let parent = parent.expect("the recording links its child");
        edit_hooks(d.path(), |mut v| {
            if v["type"] == "session_start" && v["sessionId"] == parent {
                v["parentSession"] = parent.clone();
            }
            Some(v)
        });
        let v = verify(d.path()).expect("verify");
        assert!(
            has(&v, Label::Fail, "as another's child"),
            "{:?}",
            v.findings()
        );
    }

    /// `events` judged with each child reaching Running and each parent
    /// Delegating.
    fn subagent_findings(
        events: &[AgentEvent],
        inference: ChildEndInference,
    ) -> Vec<(Label, String)> {
        let reaches: Vec<(AgentId, Reach)> = events
            .iter()
            .filter_map(|e| match e {
                AgentEvent::SessionStart {
                    agent_id,
                    parent_id: Some(parent),
                    ..
                } => Some([(*agent_id, Reach::Running), (*parent, Reach::Delegating)]),
                _ => None,
            })
            .flatten()
            .collect();
        let mut findings = Vec::new();
        subagent(
            events,
            &reaches,
            inference,
            ChildStart::Called,
            &mut findings,
        );
        findings
    }

    fn child_unended(events: &[AgentEvent], inference: ChildEndInference) -> bool {
        subagent_findings(events, inference)
            .iter()
            .any(|f| f.1.contains("never ended"))
    }

    #[test]
    fn an_untracked_task_end_ends_the_child_only_where_any_task_end_does() {
        use crate::source::ToolDetail;
        let (parent, child) = (
            AgentId::from_parts("reasonix", "p"),
            AgentId::from_parts("reasonix", "p:subagent:call_1"),
        );
        let session = |agent_id, id: &str, parent_id| AgentEvent::SessionStart {
            agent_id,
            source: "reasonix".into(),
            session_id: id.into(),
            cwd: PathBuf::from("/proj"),
            parent_id,
        };
        let started = |agent_id, detail| AgentEvent::ToolUseStart {
            agent_id,
            tool_use_id: None,
            detail: Some(detail),
            copy_id: None,
        };
        let end = |agent_id| AgentEvent::ToolUseEnd {
            agent_id,
            tool_use_id: None,
        };
        let read = || ToolDetail::from("read_file");
        // As a reasonix dispatch decodes: no call id, and its return re-states
        // the Task its end closes.
        let run = vec![
            session(parent, "p", None),
            started(parent, ToolDetail::Task),
            session(child, "p:subagent:call_1", Some(parent)),
            started(child, read()),
            end(child),
            started(parent, ToolDetail::Task),
            end(parent),
        ];
        assert_eq!(
            subagent_findings(&run, ChildEndInference::AnyTaskEnd),
            vec![]
        );
        let mut turn_ended = run.clone();
        turn_ended[6] = AgentEvent::turn_end(parent);
        assert_eq!(
            subagent_findings(&turn_ended, ChildEndInference::AnyTaskEnd),
            vec![],
            "a turn's end is an id-less end too"
        );
        for inference in [ChildEndInference::None, ChildEndInference::TaskDrain] {
            assert!(child_unended(&run, inference), "{inference:?}");
        }
        let mut own_tool = run.clone();
        own_tool[5] = started(parent, read());
        assert!(
            child_unended(&own_tool, ChildEndInference::AnyTaskEnd),
            "the parent's own tool ending is no dispatch's"
        );
    }

    #[test]
    fn a_tracked_dispatch_end_ends_the_child_only_under_task_drain_or_any_task_end() {
        use crate::source::ToolDetail;
        let (parent, child) = (
            AgentId::from_parts("copilot", "root"),
            AgentId::from_parts("copilot", "call_1"),
        );
        let session = |agent_id, id: &str, parent_id| AgentEvent::SessionStart {
            agent_id,
            source: "copilot".into(),
            session_id: id.into(),
            cwd: PathBuf::from("/proj"),
            parent_id,
        };
        let started = |agent_id, id: &str, detail| AgentEvent::ToolUseStart {
            agent_id,
            tool_use_id: Some(id.into()),
            detail: Some(detail),
            copy_id: None,
        };
        let run = vec![
            session(parent, "root", None),
            started(parent, "call_1", ToolDetail::Task),
            session(child, "call_1", Some(parent)),
            started(child, "view_1", "view".into()),
            AgentEvent::ToolUseEnd {
                agent_id: parent,
                tool_use_id: Some("call_1".into()),
            },
        ];
        for inference in [ChildEndInference::TaskDrain, ChildEndInference::AnyTaskEnd] {
            assert_eq!(subagent_findings(&run, inference), vec![], "{inference:?}");
        }
        for inference in [
            ChildEndInference::None,
            ChildEndInference::Durable,
            ChildEndInference::OwnTurnEnd,
        ] {
            assert!(child_unended(&run, inference), "{inference:?}");
        }
    }

    #[test]
    fn a_child_error_takes_no_child_work_but_the_parents_end() {
        use crate::source::ToolDetail;
        let (parent, child) = (
            AgentId::from_parts("copilot", "root"),
            AgentId::from_parts("copilot", "call_1"),
        );
        let session = |agent_id, id: &str, parent_id| AgentEvent::SessionStart {
            agent_id,
            source: "copilot".into(),
            session_id: id.into(),
            cwd: PathBuf::from("/proj"),
            parent_id,
        };
        // A child whose request errs ends, then the dispatch, then the parent's
        // turn; copilot's `-p` ends its session instead (`shut_down` below).
        let run = vec![
            session(parent, "root", None),
            AgentEvent::ToolUseStart {
                agent_id: parent,
                tool_use_id: Some("call_1".into()),
                detail: Some(ToolDetail::Task),
                copy_id: None,
            },
            session(child, "call_1", Some(parent)),
            AgentEvent::SessionEnd {
                agent_id: child,
                as_child: true,
            },
            AgentEvent::ToolUseEnd {
                agent_id: parent,
                tool_use_id: Some("call_1".into()),
            },
            AgentEvent::turn_end(parent),
        ];
        let judged = |events: &[AgentEvent], reaches: &[(AgentId, Reach)], inference| {
            let mut findings = Vec::new();
            child_ended_early(events, reaches, inference, &mut findings);
            findings.into_iter().map(|f| f.1).collect::<Vec<_>>()
        };
        let (delegating, drain) = ([(parent, Reach::Delegating)], ChildEndInference::TaskDrain);
        assert_eq!(judged(&run, &delegating, drain), Vec::<String>::new());
        let unended = &run[..run.len() - 1];
        assert_eq!(
            judged(unended, &delegating, drain),
            ["the parent's turn or session never ended"]
        );
        let shut_down: Vec<_> = unended
            .iter()
            .cloned()
            .chain([AgentEvent::SessionEnd {
                agent_id: parent,
                as_child: false,
            }])
            .collect();
        assert_eq!(judged(&shut_down, &delegating, drain), Vec::<String>::new());
        // Where no dispatch end ends a child, only its own end does.
        let mut unended = run.clone();
        unended.remove(3);
        assert_eq!(
            judged(&unended, &delegating, ChildEndInference::None),
            ["the child session never ended"]
        );
        assert_eq!(
            judged(&run, &[], drain),
            ["the parent never went Delegating"]
        );
    }

    /// A background word anywhere in the run spares the child its dispatch's
    /// end, though `events` hold it after that end: verify reads no time order.
    #[test]
    fn a_background_word_anywhere_spares_a_dispatched_child_its_calls_end() {
        let (parent, child) = (
            AgentId::from_parts("claude-code", "s"),
            AgentId::from_parts("claude-code", "agent-a1"),
        );
        let run = |late: Option<AgentEvent>| {
            let mut events = vec![
                AgentEvent::SessionStart {
                    agent_id: parent,
                    source: "claude-code".into(),
                    session_id: "s".into(),
                    cwd: PathBuf::from("/proj"),
                    parent_id: None,
                },
                AgentEvent::SessionStart {
                    agent_id: child,
                    source: "claude-code".into(),
                    session_id: "agent-a1".into(),
                    cwd: PathBuf::from("/proj"),
                    parent_id: Some(parent),
                },
                AgentEvent::Dispatched {
                    agent_id: child,
                    parent_id: parent,
                    tool_use_id: "toolu_a".into(),
                },
                AgentEvent::ToolUseEnd {
                    agent_id: parent,
                    tool_use_id: Some("toolu_a".into()),
                },
            ];
            events.extend(late);
            let mut findings = Vec::new();
            delegated(
                &events,
                &[],
                ChildEndInference::None,
                ChildStart::Scripted,
                &mut findings,
            );
            findings
        };
        assert_eq!(run(None), vec![]);
        let late = AgentEvent::ParentLink {
            agent_id: child,
            parent_id: parent,
        };
        assert_eq!(
            run(Some(late)),
            [(Label::Fail, "the child session never ended".to_owned())]
        );
    }

    #[test]
    fn only_a_durable_or_own_turn_ended_child_ends_with_its_own_turn() {
        use crate::source::ToolDetail;
        let (parent, child) = (
            AgentId::from_parts("opencode", "ses_parent"),
            AgentId::from_parts("opencode", "ses_child"),
        );
        let started = |agent_id, id: &str, detail| AgentEvent::ToolUseStart {
            agent_id,
            tool_use_id: Some(id.into()),
            detail: Some(detail),
            copy_id: None,
        };
        let turn_end = AgentEvent::turn_end;
        let session = |agent_id, id: &str, parent_id| AgentEvent::SessionStart {
            agent_id,
            source: "opencode".into(),
            session_id: id.into(),
            cwd: PathBuf::from("/proj"),
            parent_id,
        };
        let run = vec![
            session(parent, "ses_parent", None),
            started(parent, "dispatch", ToolDetail::Task),
            session(child, "ses_child", Some(parent)),
            started(child, "read", "read".into()),
            turn_end(child),
        ];
        for inference in [ChildEndInference::Durable, ChildEndInference::OwnTurnEnd] {
            assert_eq!(subagent_findings(&run, inference), vec![], "{inference:?}");
        }
        for (reaches, missing) in [
            (
                [(parent, Reach::Running), (parent, Reach::Delegating)],
                "the child's tool never went Running",
            ),
            (
                [(child, Reach::Running), (child, Reach::Delegating)],
                "the parent never went Delegating",
            ),
        ] {
            let mut findings = Vec::new();
            subagent(
                &run,
                &reaches,
                ChildEndInference::Durable,
                ChildStart::Called,
                &mut findings,
            );
            assert!(
                findings.iter().any(|f| f.1 == missing),
                "a class one slot reached is not another's: {findings:?}"
            );
        }
        let parent_turn: Vec<_> = run[..run.len() - 1]
            .iter()
            .cloned()
            .chain([turn_end(parent)])
            .collect();
        for inference in [ChildEndInference::Durable, ChildEndInference::OwnTurnEnd] {
            assert!(
                child_unended(&parent_turn, inference),
                "{inference:?}: only the child's own turn ends it"
            );
        }
        for inference in [
            ChildEndInference::None,
            ChildEndInference::TaskDrain,
            ChildEndInference::AnyTaskEnd,
        ] {
            assert!(child_unended(&run, inference), "{inference:?}");
            let mut ended = run.clone();
            ended.push(AgentEvent::SessionEnd {
                agent_id: child,
                as_child: true,
            });
            assert_eq!(
                subagent_findings(&ended, inference),
                vec![],
                "{inference:?}"
            );
        }
    }

    #[test]
    fn a_recorded_dsh_subagent_run_passes() {
        let d = recorded("dsh", "subagent", DS_DELEGATE_SCENE);
        let v = verify(d.path()).expect("verify");
        assert_eq!(v.label(), Label::Pass, "{:?}", v.findings());
    }

    #[test]
    fn a_child_that_names_no_parent_or_never_ends_fails() {
        // The lines that end each child: dsh's own end, reasonix's dispatch
        // return and its turn's end (either ends the parent's id-less Task,
        // under AnyTaskEnd), and claude-code's notice on its root's transcript.
        let dsh: fn(&Value) -> bool =
            |v| v["type"] == "session_end" && v.get("parentSession").is_some();
        let reasonix: fn(&Value) -> bool = |v| {
            v["event"] == "Stop" || (v["event"] == "PostToolUse" && v["toolName"] == "spawn_agents")
        };
        let never = "child session never ended";
        for (source, scene, end) in [
            ("dsh", DS_DELEGATE_SCENE, dsh),
            ("reasonix", RX_DELEGATE_SCENE, reasonix),
        ] {
            let d = recorded(source, "subagent", scene);
            let v = verify(d.path()).expect("verify");
            assert!(!has(&v, Label::Fail, never), "{source}: {:?}", v.findings());
            edit_hooks(d.path(), |v| (!end(&v)).then_some(v));
            let v = verify(d.path()).expect("verify");
            assert!(has(&v, Label::Fail, never), "{source}: {:?}", v.findings());
        }
        let d = recorded("claude-code", "subagent", CC_DELEGATE_SCENE);
        let v = verify(d.path()).expect("verify");
        assert!(!has(&v, Label::Fail, never), "{:?}", v.findings());
        edit_transcripts(d.path(), |line| !line.contains("task-notification"));
        let v = verify(d.path()).expect("verify");
        assert!(has(&v, Label::Fail, never), "{:?}", v.findings());
        let d = recorded("dsh", "subagent", DS_DELEGATE_SCENE);
        edit_hooks(d.path(), |mut v| {
            if let Some(o) = v.as_object_mut() {
                o.remove("parentSession");
            }
            Some(v)
        });
        let v = verify(d.path()).expect("verify");
        assert!(
            has(&v, Label::Fail, "as another's child"),
            "{:?}",
            v.findings()
        );
    }

    #[test]
    fn a_child_still_in_the_scene_after_the_cli_exited_fails() {
        // A child renamed after its task carries no source prefix (grok's).
        let scene = "agents=[ds\u{b7}proj@0:running(Delegating), \
                     Read the note@1:running(read)]\n\
                     agents=[Read the note@1:idle] daemons=[]\n";
        let d = recorded("dsh", "subagent", scene);
        let v = verify(d.path()).expect("verify");
        assert!(
            has(&v, Label::Fail, "after the CLI exited"),
            "{:?}",
            v.findings()
        );
    }

    #[test]
    fn a_recorded_codex_tool_run_passes() {
        let d = recorded("codex", "tool-run", CX_SCENE);
        let v = verify(d.path()).expect("verify");
        assert_eq!(v.label(), Label::Pass, "{:?}", v.findings());
    }

    #[test]
    fn a_tool_run_whose_scene_shows_only_its_open_turn_fails() {
        let scene = "agents=[cx\u{b7}proj@0:running]\nagents=[] daemons=[]\n";
        let d = recorded("codex", "tool-run", scene);
        let v = verify(d.path()).expect("verify");
        assert!(
            has(&v, Label::Fail, "never showed a cx\u{b7} agent running("),
            "{:?}",
            v.findings()
        );
    }

    #[test]
    fn a_recorded_codex_subagent_run_passes() {
        let d = recorded("codex", "subagent", CX_DELEGATE_SCENE);
        let v = verify(d.path()).expect("verify");
        assert_eq!(v.label(), Label::Pass, "{:?}", v.findings());
    }

    #[test]
    fn a_recorded_opencode_subagent_run_passes() {
        let d = recorded("opencode", "subagent", OC_DELEGATE_SCENE);
        let v = verify(d.path()).expect("verify");
        assert_eq!(v.label(), Label::Pass, "{:?}", v.findings());
    }

    #[test]
    fn a_recorded_grok_run_passes_each_scenario() {
        for (name, scene) in [
            ("tool-run", GK_SCENE),
            ("tool-error", GK_ERROR_SCENE),
            ("subagent", GK_DELEGATE_SCENE),
            ("background-subagent", GK_DELEGATE_SCENE),
        ] {
            let d = recorded("grok", name, scene);
            let v = verify(d.path()).expect("verify");
            assert_eq!(v.label(), Label::Pass, "{name}: {:?}", v.findings());
        }
    }

    #[test]
    fn a_recorded_copilot_run_passes_each_scenario() {
        for (name, scene) in [
            ("tool-run", CP_SCENE),
            ("resume", CP_SCENE),
            ("autopilot", CP_AUTOPILOT_SCENE),
            ("permission", CP_REQUIRES_ACTION_SCENE),
            ("subagent", CP_DELEGATE_SCENE),
            ("background-subagent", CP_DELEGATE_SCENE),
            ("subagent-stop-hook", CP_DELEGATE_SCENE),
            ("child-error", CP_CHILD_ERROR_SCENE),
        ] {
            let d = recorded("copilot", name, scene);
            let v = verify(d.path()).expect("verify");
            assert_eq!(v.label(), Label::Pass, "{name}: {:?}", v.findings());
        }
    }

    #[test]
    fn a_second_turn_passes_only_once_it_ran_and_exited_clean() {
        let src = crate::harness::sources_root().join("claude_code/fixtures/ultra-effort-hermetic");
        let judged = |end, second: Option<crate::harness::SecondTurn>| {
            let d = run_of(&src, "claude-code", "ultra-effort", CC_SCENE);
            write_manifest(d.path(), "claude-code", |m| {
                m.scenario = "ultra-effort".into();
                m.capture.end = end;
                m.capture.second_turn = second;
            });
            verify(d.path()).expect("verify")
        };
        let second = |end| Some(crate::harness::SecondTurn { end });
        let v = judged(ProcessExit::Exited(0), second(ProcessExit::Exited(0)));
        assert_eq!(v.label(), Label::Pass, "{:?}", v.findings());
        assert!(has(
            &judged(ProcessExit::Exited(0), None),
            Label::Fail,
            "named no session for its second turn"
        ));
        assert!(has(
            &judged(ProcessExit::Exited(0), second(ProcessExit::Exited(1))),
            Label::Blocked,
            "second turn exit 1"
        ));
        assert!(has(
            &judged(ProcessExit::Exited(0), second(ProcessExit::OutOfTime)),
            Label::Blocked,
            "second turn was killed"
        ));
        let v = judged(ProcessExit::Exited(1), None);
        assert_eq!(v.label(), Label::Blocked, "{:?}", v.findings());
        assert!(
            !has(&v, Label::Fail, "named no session"),
            "a first turn that never ran is the CLI's, not pixtuoid's: {:?}",
            v.findings()
        );
    }

    #[test]
    fn a_nested_run_whose_children_all_sit_under_the_root_fails() {
        let d = recorded("copilot", "background-subagent", CP_DELEGATE_SCENE);
        for t in crate::harness::capture_files_under("copilot", d.path()) {
            let text = std::fs::read_to_string(&t).expect("read");
            let flat: String = text
                .lines()
                .map(|l| {
                    let mut v: Value = serde_json::from_str(l).expect("recorded JSON");
                    if let Some(data) = v["data"].as_object_mut() {
                        data.remove("parentId");
                    }
                    format!("{v}\n")
                })
                .collect();
            std::fs::write(&t, flat).expect("write");
        }
        assert!(has(
            &verify(d.path()).expect("verify"),
            Label::Fail,
            "no child registered under another child"
        ));
    }

    #[test]
    fn a_recorded_child_error_whose_parent_never_ends_fails() {
        let d = recorded("copilot", "child-error", CP_CHILD_ERROR_SCENE);
        edit_transcripts(d.path(), |line| {
            !line.contains(r#""type":"session.shutdown""#)
        });
        assert!(has(
            &verify(d.path()).expect("verify"),
            Label::Fail,
            "the parent's turn or session never ended"
        ));
    }

    #[test]
    fn a_recorded_claude_code_tool_run_passes() {
        let d = recorded("claude-code", "tool-run", CC_SCENE);
        let v = verify(d.path()).expect("verify");
        assert_eq!(v.label(), Label::Pass, "{:?}", v.findings());
    }

    #[test]
    fn a_recorded_claude_code_run_passes_each_delegating_scenario() {
        for name in [
            "subagent-stop-hook",
            "subagent-stop-hook-fg",
            "subagent-interrupt",
            "subagent-busy-parent",
            "workflow",
        ] {
            let d = recorded("claude-code", name, CC_DELEGATE_SCENE);
            let v = verify(d.path()).expect("verify");
            assert_eq!(v.label(), Label::Pass, "{name}: {:?}", v.findings());
        }
    }

    /// A foreground child ends with the call that ran it, which only its meta
    /// pairs it with; a child's call after that end is work past it.
    #[test]
    fn a_foreground_child_its_meta_never_paired_or_that_works_past_its_call_fails() {
        for name in ["subagent-stop-hook-fg", "subagent-interrupt"] {
            let d = recorded("claude-code", name, CC_DELEGATE_SCENE);
            for f in crate::harness::capture_files_under("claude-code", d.path()) {
                if f.to_string_lossy().ends_with(".meta.json") {
                    std::fs::remove_file(&f).expect("remove the meta");
                }
            }
            let v = verify(d.path()).expect("verify");
            assert!(
                has(&v, Label::Fail, "the child session never ended"),
                "{name}: {:?}",
                v.findings()
            );
        }
        let d = recorded("claude-code", "subagent-stop-hook-fg", CC_DELEGATE_SCENE);
        let post = |v: &Value| v["hook_event_name"] == "PostToolUse";
        // The dispatch's post, moved to just past the child's first call.
        reorder_hooks(d.path(), |lines| {
            let child_post = (lines.iter())
                .find(|v| post(v) && v.get("agent_id").is_some())
                .and_then(|v| v[FORWARDED_AT_STAMP].as_u64())
                .expect("the child's first call ends");
            for v in lines.iter_mut() {
                if post(v) && v.get("agent_id").is_none() {
                    v[FORWARDED_AT_STAMP] = (child_post + 1).into();
                }
            }
        });
        let v = verify(d.path()).expect("verify");
        assert!(
            has(&v, Label::Fail, "a child worked past its end"),
            "{:?}",
            v.findings()
        );
    }

    #[test]
    fn a_session_id_that_splits_the_run_into_two_agents_fails() {
        let d = recorded("codex", "tool-run", CX_SCENE);
        let mut first = true;
        edit_hooks(d.path(), |mut v| {
            if std::mem::take(&mut first) {
                v["session_id"] = "another-session".into();
            }
            Some(v)
        });
        assert!(has(
            &verify(d.path()).expect("verify"),
            Label::Fail,
            "must decode to 1 agent(s)"
        ));
    }

    #[test]
    fn a_tmp_cwd_is_its_private_tmp_workspace_where_neither_exists() {
        let start = |cwd: &str| AgentEvent::SessionStart {
            agent_id: crate::AgentId::from_parts("omp", "s"),
            source: "omp".into(),
            session_id: "s".into(),
            cwd: cwd.into(),
            parent_id: None,
        };
        let ws = Path::new("/private/tmp/pixtuoid-judged-elsewhere/proj");
        for cwd in [
            "/tmp/pixtuoid-judged-elsewhere/proj",
            "/private/tmp/pixtuoid-judged-elsewhere/proj",
        ] {
            let mut f = Vec::new();
            started_in(&[start(cwd)], ws, 1, false, &mut f);
            assert!(f.is_empty(), "{cwd}: {f:?}");
        }
        let mut f = Vec::new();
        started_in(
            &[start("/tmp/pixtuoid-judged-elsewhere/other")],
            ws,
            1,
            false,
            &mut f,
        );
        assert!(has(&Verdict::new(f), Label::Fail, "is not the workspace"));
    }

    #[test]
    fn a_cwd_outside_the_workspace_fails() {
        let d = recorded("codex", "tool-run", CX_SCENE);
        write_manifest(d.path(), "codex", |m| {
            m.capture.workspace = PathBuf::from("/elsewhere")
        });
        let v = verify(d.path()).expect("verify");
        assert!(
            has(&v, Label::Fail, "is not the workspace"),
            "{:?}",
            v.findings()
        );
    }

    #[test]
    fn a_childs_own_event_names_its_cwd_unless_children_inherit_it() {
        let id = |id: &str| crate::AgentId::from_parts("grok", id);
        let start = |agent: &str, cwd: &str, parent: Option<&str>| AgentEvent::SessionStart {
            agent_id: id(agent),
            source: "grok".into(),
            session_id: agent.into(),
            cwd: cwd.into(),
            parent_id: parent.map(id),
        };
        let backfill = |agent: &str, cwd: &str| AgentEvent::Identity {
            agent_id: id(agent),
            source: "grok".into(),
            session_id: agent.into(),
            cwd: Some(cwd.into()),
            pid: None,
        };
        let ws = Path::new("/w");
        let judged_inheriting = |events: &[AgentEvent], inherit: bool| {
            let mut f = Vec::new();
            started_in(events, ws, 2, inherit, &mut f);
            Verdict::new(f)
        };
        let judged = |events: &[AgentEvent]| judged_inheriting(events, false);
        let root = start("p", "/w", None);
        // A child registered with no cwd.
        let child = start("c", "", Some("p"));
        let v = judged(&[root.clone(), child.clone(), backfill("c", "/w")]);
        assert_eq!(v.label(), Label::Pass, "{:?}", v.findings());
        // The root naming the workspace does not stand in for the child, unless
        // the CLI's children run where their parent does.
        let v = judged(&[root.clone(), child.clone()]);
        assert!(has(&v, Label::Fail, "never named"), "{:?}", v.findings());
        let v = judged_inheriting(&[root.clone(), child.clone()], true);
        assert_eq!(v.label(), Label::Pass, "{:?}", v.findings());
        // A back-filled cwd is held to the workspace too, inherited or not.
        for inherit in [false, true] {
            let v = judged_inheriting(
                &[root.clone(), child.clone(), backfill("c", "/elsewhere")],
                inherit,
            );
            assert!(
                has(&v, Label::Fail, "is not the workspace"),
                "{:?}",
                v.findings()
            );
        }
        // A root that loses its cwd is no child awaiting one.
        let v = judged(&[start("p", "", None), start("c", "/w", Some("p"))]);
        assert!(
            has(&v, Label::Fail, "is not the workspace"),
            "{:?}",
            v.findings()
        );
    }

    #[test]
    fn a_succession_completes_with_no_model_request_and_only_on_a_clean_exit() {
        let completed = |shape, end, requests| {
            let m = manifest("omp", |m| {
                m.capture.end = end;
                m.requests = requests;
            });
            completed_turn(&m, shape, &mut Vec::new())
        };
        assert!(completed(Shape::Succession, ProcessExit::Exited(0), 0));
        assert!(!completed(Shape::Succession, ProcessExit::Exited(1), 0));
        assert!(
            !completed(Shape::Succession, ProcessExit::Signalled, 0),
            "a signal ends no turn"
        );
        assert!(
            !completed(Shape::Succession, ProcessExit::OutOfTime, 0),
            "nor does the budget"
        );
        assert!(
            !completed(Shape::ToolRun, ProcessExit::Exited(0), 0),
            "a turn that asks the model"
        );
    }

    #[test]
    fn a_succession_ends_its_first_session_and_starts_a_root_after_it() {
        let id = |id: &str| crate::AgentId::from_parts("omp", id);
        let start = |agent: &str, parent: Option<&str>| AgentEvent::SessionStart {
            agent_id: id(agent),
            source: "omp".into(),
            session_id: agent.into(),
            cwd: "/w".into(),
            parent_id: parent.map(id),
        };
        let end = |agent: &str| AgentEvent::SessionEnd {
            agent_id: id(agent),
            as_child: false,
        };
        let judged = |events: &[AgentEvent]| {
            let mut f = Vec::new();
            succession(events, &mut f);
            Verdict::new(f)
        };
        let v = judged(&[start("a", None), end("a"), start("b", None), end("b")]);
        assert_eq!(v.label(), Label::Pass, "{:?}", v.findings());
        let v = judged(&[start("a", None), start("b", None), end("a")]);
        assert_eq!(
            v.label(),
            Label::Pass,
            "an end's arrival order is its shim's"
        );
        // A quit that won the race with the command: one session, ended.
        let v = judged(&[start("a", None), end("a")]);
        assert!(
            has(&v, Label::Fail, "no session succeeded"),
            "{:?}",
            v.findings()
        );
        let v = judged(&[start("a", None), start("b", None), end("b")]);
        assert!(has(&v, Label::Fail, "never ended"), "{:?}", v.findings());
        let v = judged(&[start("a", None), end("a"), start("b", Some("a"))]);
        assert!(has(&v, Label::Fail, "as a child"), "{:?}", v.findings());
    }

    #[test]
    fn a_run_with_no_session_start_fails() {
        // Not codex: its UserPromptSubmit decodes to a SessionStart too.
        let d = recorded("claude-code", "tool-run", CC_SCENE);
        edit_hooks(d.path(), |v| {
            (v["hook_event_name"] != "SessionStart").then_some(v)
        });
        blank_transcripts(d.path());
        let v = verify(d.path()).expect("verify");
        assert!(
            has(&v, Label::Fail, "no SessionStart decoded"),
            "{:?}",
            v.findings()
        );
    }

    #[test]
    fn a_tool_that_never_ends_fails() {
        // Its turn's end would end the call too.
        let d = recorded("claude-code", "tool-run", CC_SCENE);
        edit_hooks(d.path(), |v| {
            (v["hook_event_name"] != "PostToolUse" && v["hook_event_name"] != "Stop").then_some(v)
        });
        blank_transcripts(d.path());
        let v = verify(d.path()).expect("verify");
        assert!(
            has(&v, Label::Fail, "the tool never ended"),
            "{:?}",
            v.findings()
        );
    }

    #[test]
    fn a_tool_its_turn_ended_has_ended() {
        let agent_id = AgentId::from_parts("kimi", "session");
        let start = AgentEvent::ToolUseStart {
            agent_id,
            tool_use_id: Some("call_1".into()),
            detail: Some("Bash: ls".into()),
            copy_id: None,
        };
        let judged = |events: &[AgentEvent]| {
            let mut findings = Vec::new();
            tool_run("tool-run", events, &[Reach::Running], &mut findings);
            findings.into_iter().map(|f| f.1).collect::<Vec<_>>()
        };
        assert_eq!(
            judged(&[start.clone(), AgentEvent::turn_end(agent_id)]),
            Vec::<String>::new()
        );
        assert_eq!(judged(&[start]), ["the tool never ended"]);
    }

    #[test]
    fn a_tool_of_no_known_kind_fails_and_a_slot_with_no_tool_never_goes_running() {
        let d = recorded("claude-code", "tool-run", CC_SCENE);
        // Both transports name the tool, so both lose it.
        blank_transcripts(d.path());
        for name in ["", "OpenNote"] {
            edit_hooks(d.path(), |mut v| {
                if v.get("tool_name").is_some() {
                    v["tool_name"] = name.into();
                }
                Some(v)
            });
            let v = verify(d.path()).expect("verify");
            assert!(
                has(&v, Label::Fail, "a kind the desk shows"),
                "{name:?}: {:?}",
                v.findings()
            );
        }

        edit_hooks(d.path(), |v| {
            (v["hook_event_name"] != "PreToolUse").then_some(v)
        });
        let v = verify(d.path()).expect("verify");
        assert!(
            has(&v, Label::Fail, "never went Running"),
            "{:?}",
            v.findings()
        );
    }

    #[test]
    fn every_tool_run_scenario_fails_when_its_tool_has_no_name() {
        let agent_id = AgentId::from_parts("grok", "session");
        for (tool, named) in [("hermetic__probe", true), ("", false)] {
            let detail = generic_tool_detail("grok", tool, None);
            let events = [
                AgentEvent::tool_use_start(agent_id, Some("call_1".into()), Some(detail)),
                AgentEvent::turn_end(agent_id),
            ];
            let mut findings = Vec::new();
            tool_run("tool-error", &events, &[Reach::Running], &mut findings);
            assert_eq!(findings.is_empty(), named, "{tool:?}: {findings:?}");
        }
    }

    #[test]
    fn a_line_the_decoder_rejects_fails() {
        let d = recorded("codex", "tool-run", CX_SCENE);
        edit_hooks(d.path(), |mut v| {
            if v["hook_event_name"] == "PreToolUse" {
                v["session_id"] = Value::Null;
            }
            Some(v)
        });
        let v = verify(d.path()).expect("verify");
        assert!(
            v.findings
                .iter()
                .any(|f| f.0 == Label::Fail && f.1.starts_with(HOOK_PAYLOADS)),
            "{:?}",
            v.findings()
        );
    }

    #[test]
    fn a_hook_the_scenario_expects_but_never_fired_fails() {
        let d = recorded("codex", "tool-run", CX_SCENE);
        edit_hooks(d.path(), |v| (v["hook_event_name"] != "Stop").then_some(v));
        let v = verify(d.path()).expect("verify");
        assert!(has(&v, Label::Fail, "must fire Stop"), "{:?}", v.findings());
    }

    #[test]
    fn a_tui_turn_that_raised_no_gate_to_refuse_fails() {
        let d = recorded("claude-code", "permission", CC_REQUIRES_ACTION_SCENE);
        let unrefused = |requests, unmatched| {
            write_manifest(d.path(), "claude-code", |m| {
                m.scenario = "permission".into();
                m.capture.end = ProcessExit::Exited(tui::UNANSWERED);
                m.requests = requests;
                m.unmatched = unmatched;
            });
            verify(d.path()).expect("verify")
        };
        let v = unrefused(2, 0);
        assert!(
            has(&v, Label::Fail, "never showed a gate"),
            "{:?}",
            v.findings()
        );
        assert_eq!(
            unrefused(0, 0).label(),
            Label::Blocked,
            "it never reached the model"
        );
        assert_eq!(
            unrefused(2, 1).label(),
            Label::Script,
            "a script that lost the turn never asked for the gated tool"
        );
        let h = recorded("codex", "tool-run", CX_SCENE);
        write_manifest(h.path(), "codex", |m| {
            m.capture.end = ProcessExit::Exited(tui::UNANSWERED)
        });
        assert_eq!(
            verify(h.path()).expect("verify").label(),
            Label::Blocked,
            "a headless CLI's own exit code"
        );
    }

    #[test]
    fn a_run_the_script_lost_before_it_blocked_is_not_judged() {
        let v = Verdict::new(vec![
            (Label::Blocked, "exit 1".into()),
            (Label::Script, "1 unmatched".into()),
        ]);
        assert_eq!((v.label(), v.judged()), (Label::Script, false));
        assert!(Verdict::new(vec![(Label::Script, "1 unmatched".into())]).judged());
    }

    #[test]
    fn an_unmatched_model_request_is_script_and_a_cli_that_never_ran_is_blocked() {
        let d = recorded("codex", "tool-run", CX_SCENE);
        write_manifest(d.path(), "codex", |m| m.unmatched = 1);
        assert_eq!(verify(d.path()).expect("verify").label(), Label::Script);
        write_manifest(d.path(), "codex", |m| {
            m.capture.end = ProcessExit::Exited(1)
        });
        assert_eq!(verify(d.path()).expect("verify").label(), Label::Blocked);
        write_manifest(d.path(), "codex", |m| m.requests = 0);
        assert_eq!(verify(d.path()).expect("verify").label(), Label::Blocked);
        write_manifest(d.path(), "codex", |m| {
            m.capture.end = ProcessExit::Exited(1);
            m.unmatched = 1;
        });
        assert_eq!(
            verify(d.path()).expect("verify").label(),
            Label::Script,
            "a CLI the script lost and that then exited is the script's finding"
        );
    }

    #[test]
    fn a_turn_killed_at_its_budget_is_blocked_and_judges_nothing() {
        let judged = |unmatched| {
            let d = recorded("codex", "tool-run", CX_SCENE);
            write_manifest(d.path(), "codex", |m| {
                m.capture.end = ProcessExit::OutOfTime;
                m.requests = 4210;
                m.unmatched = unmatched;
            });
            verify(d.path()).expect("verify")
        };
        let v = judged(0);
        let killed = format!(
            "the {:?} budget ran out after 4210 model requests",
            TURN_BUDGET.here()
        );
        assert_eq!(v.label(), Label::Blocked, "{:?}", v.findings());
        assert!(has(&v, Label::Blocked, &killed), "{:?}", v.findings());
        assert!(!v.judged(), "its lifecycle and census included");
        assert_eq!(
            judged(1).label(),
            Label::Script,
            "a request no script line answers is the script's alone"
        );
    }

    #[test]
    fn a_lifecycle_turn_a_budget_killed_blames_no_uninstall() {
        let d = lifecycle_run(&sound(), 0);
        write_manifest(d.path(), "codex", |m| {
            m.capture.end = ProcessExit::OutOfTime
        });
        let v = verify_lifecycle(d.path()).expect("verify");
        assert!(
            has(&v, Label::Blocked, "after 2 model requests"),
            "{:?}",
            v.findings()
        );
        assert!(!has(&v, Label::Fail, "uninstall"), "{:?}", v.findings());
        assert!(!v.judged());
    }

    #[test]
    fn an_incomplete_capture_is_blocked_and_judges_nothing() {
        const WHY: &str = "the daemon outlived its stdin and was killed";
        let judged = |end| {
            let d = recorded("codex", "tool-run", CX_SCENE);
            write_manifest(d.path(), "codex", |m| {
                m.capture.end = end;
                m.capture.incomplete = Some(WHY.into());
            });
            verify(d.path()).expect("verify")
        };
        let v = judged(ProcessExit::Exited(0));
        assert!(has(&v, Label::Blocked, WHY), "{:?}", v.findings());
        assert!(!v.judged());
        let v = judged(ProcessExit::OutOfTime);
        assert!(
            has(&v, Label::Blocked, "turn was killed"),
            "the kill comes first: {:?}",
            v.findings()
        );
        let d = lifecycle_run(&sound(), 0);
        write_manifest(d.path(), "codex", |m| {
            m.capture.incomplete = Some(WHY.into())
        });
        let v = verify_lifecycle(d.path()).expect("verify");
        assert!(has(&v, Label::Blocked, WHY), "{:?}", v.findings());
        assert!(!has(&v, Label::Fail, "uninstall"), "{:?}", v.findings());
    }

    /// A server stop fails the run on a non-zero exit or on a stamped pid it left
    /// running, whatever else the run shows.
    #[test]
    fn a_run_whose_server_was_not_stopped_fails() {
        let d = recorded("hermes", "tool-run", "agents=[] daemons=[]\n");
        let outlived = |dir: &Path| {
            has(
                &verify(dir).expect("verify"),
                Label::Fail,
                "outlived the run",
            )
        };
        assert!(!outlived(d.path()));
        let stop = |exit, outlived| Some(ServerStop { exit, outlived });
        for server_stop in [
            None,
            stop(ProcessExit::Exited(1), Vec::new()),
            stop(ProcessExit::Exited(0), vec![4242]),
        ] {
            write_manifest(d.path(), "hermes", |m| {
                m.capture.server_stop = server_stop.clone();
            });
            assert!(outlived(d.path()), "{server_stop:?}");
        }
    }

    #[test]
    fn a_tui_turn_its_driver_gave_up_on_is_blocked_for_the_drivers_reason() {
        const WHY: &str = "the screen stood still with the turn unfinished";
        let d = recorded("claude-code", "permission", CC_REQUIRES_ACTION_SCENE);
        write_manifest(d.path(), "claude-code", |m| {
            m.scenario = "permission".into();
            m.capture.end = ProcessExit::Exited(tui::GAVE_UP);
            m.capture.give_up_reason = Some(WHY.into());
        });
        let v = verify(d.path()).expect("verify");
        assert!(has(&v, Label::Blocked, WHY), "{:?}", v.findings());
        assert!(
            !has(&v, Label::Blocked, "did not redirect"),
            "the driver said why: {:?}",
            v.findings()
        );
    }

    #[test]
    fn a_daemon_s_turn_shows_running_then_idle_then_gone() {
        let judged = |scene: &str| {
            let d = recorded("openclaw", "tool-run", scene);
            verify(d.path()).expect("verify").findings().to_vec()
        };
        let frame = |state: &str| format!("agents=[] daemons=[openclaw@59871:{state}]\n");
        let gone = "agents=[] daemons=[]\n";
        let ran = [
            frame("idle"),
            frame("running"),
            frame("idle"),
            frame("down"),
        ]
        .concat();
        assert_eq!(judged(&(ran.clone() + gone)), vec![]);
        assert_eq!(
            judged(&ran),
            vec![],
            "down is stopped, before its linger ends"
        );
        let never_running = [frame("idle"), frame("down")].concat() + gone;
        assert!(
            judged(&never_running)[0].1.contains("running"),
            "{:?}",
            judged(&never_running)
        );
        let never_settled = [frame("running"), frame("down")].concat() + gone;
        assert!(judged(&never_settled)[0].1.contains("idle"));
        let idle_only_before = [frame("idle"), frame("running"), frame("down")].concat() + gone;
        assert!(judged(&idle_only_before)[0].1.contains("idle"));
        let lingering = [frame("running"), frame("idle")].concat();
        assert!(judged(&lingering)[0].1.contains("still up"));
    }

    #[test]
    fn a_daemon_s_failed_turn_settles_degraded() {
        let judged = |scene: &str| {
            let d = recorded("openclaw", "model-error", scene);
            write_manifest(d.path(), "openclaw", |m| {
                m.scenario = "model-error".into();
                m.capture.end = ProcessExit::Exited(1);
            });
            verify(d.path()).expect("verify").findings().to_vec()
        };
        let frame = |state: &str| format!("agents=[] daemons=[openclaw@55306:{state}]\n");
        let gone = "agents=[] daemons=[]\n";
        let failed = [
            frame("idle"),
            frame("running"),
            frame("degraded"),
            frame("down"),
        ]
        .concat();
        assert_eq!(judged(&(failed + gone)), vec![]);
        let sound = [frame("running"), frame("idle"), frame("down")].concat() + gone;
        assert!(
            judged(&sound)[0].1.contains("degraded"),
            "{:?}",
            judged(&sound)
        );
    }

    #[test]
    fn only_a_turn_scripted_to_fail_may_exit_non_zero() {
        let scene = "agents=[] daemons=[openclaw@55306:running]\n\
                     agents=[] daemons=[openclaw@55306:degraded]\n\
                     agents=[] daemons=[openclaw@55306:down]\nagents=[] daemons=[]\n";
        let judged = |scenario: &str, end, requests| {
            let d = recorded("openclaw", "model-error", scene);
            write_manifest(d.path(), "openclaw", |m| {
                m.scenario = scenario.into();
                m.capture.end = end;
                m.requests = requests;
            });
            has(
                &verify(d.path()).expect("verify"),
                Label::Blocked,
                "did not complete",
            )
        };
        assert!(!judged("model-error", ProcessExit::Exited(1), 1));
        assert!(
            judged("model-error", ProcessExit::Exited(1), 0),
            "it never reached the model"
        );
        assert!(
            judged("model-error", ProcessExit::Signalled, 1),
            "a signal ends no turn"
        );
        assert!(judged("tool-run", ProcessExit::Exited(1), 1));
    }

    #[test]
    fn a_recorded_agent_model_error_run_passes_on_its_failure_hook() {
        let run = |edit: fn(&Path)| {
            let d = recorded(
                "opencode",
                "model-error",
                "agents=[oc\u{b7}proj@0:idle]\nagents=[] daemons=[]\n",
            );
            write_manifest(d.path(), "opencode", |m| {
                m.scenario = "model-error".into();
                m.capture.end = ProcessExit::Exited(1);
            });
            edit(d.path());
            verify(d.path()).expect("verify")
        };
        let v = run(|_| {});
        assert_eq!(v.label(), Label::Pass, "{:?}", v.findings());
        let v = run(|d| {
            edit_hooks(d, |v| {
                (v["type"] != "session.execution.failed").then_some(v)
            })
        });
        assert!(
            has(&v, Label::Fail, "session.execution.failed"),
            "{:?}",
            v.findings()
        );
        assert!(has(&v, Label::Fail, "never ended"), "{:?}", v.findings());
    }

    #[test]
    fn a_failed_or_cancelled_turn_is_held_to_its_end() {
        let agent_id = AgentId::from_parts("kimi", "session");
        let judged = |end: AgentEvent| {
            let mut findings = Vec::new();
            turn_ended(&[end], &mut findings);
            findings
        };
        assert_eq!(judged(AgentEvent::turn_end(agent_id)), vec![]);
        for tool_use_id in [None, Some("call".to_owned())] {
            assert!(
                judged(AgentEvent::ToolUseEnd {
                    agent_id,
                    tool_use_id
                })
                .iter()
                .any(|f| f.1.contains("never ended"))
            );
        }
    }

    #[test]
    fn a_recorded_codex_cancel_passes_only_on_its_aborted_turn() {
        let run = |cut: bool| {
            let d = recorded(
                "codex",
                "cancel",
                "agents=[cx\u{b7}proj@0:idle]\nagents=[] daemons=[]\n",
            );
            if cut {
                edit_transcripts(d.path(), |l| !l.contains("\"turn_aborted\""));
            }
            verify(d.path()).expect("verify")
        };
        let v = run(false);
        assert_eq!(v.label(), Label::Pass, "{:?}", v.findings());
        let v = run(true);
        assert!(has(&v, Label::Fail, "never ended"), "{:?}", v.findings());
    }

    #[test]
    fn a_recorded_opencode_cancel_passes_only_on_its_interrupted_execution() {
        let run = |cut: bool| {
            let d = recorded(
                "opencode",
                "cancel",
                "agents=[oc\u{b7}proj@0:idle]\nagents=[] daemons=[]\n",
            );
            if cut {
                edit_hooks(d.path(), |v| {
                    (v["type"] != "session.execution.interrupted").then_some(v)
                });
            }
            verify(d.path()).expect("verify")
        };
        let v = run(false);
        assert_eq!(v.label(), Label::Pass, "{:?}", v.findings());
        let v = run(true);
        assert!(has(&v, Label::Fail, "never ended"), "{:?}", v.findings());
    }

    #[test]
    fn a_scene_that_never_shows_the_agent_running_fails() {
        let d = recorded(
            "codex",
            "tool-run",
            "agents=[cx\u{b7}proj@0:idle]\nagents=[]\n",
        );
        let v = verify(d.path()).expect("verify");
        assert!(has(&v, Label::Fail, "never showed"), "{:?}", v.findings());
    }

    #[test]
    fn an_agent_still_in_the_scene_after_the_cli_exited_fails() {
        let scene =
            "agents=[cx\u{b7}proj@0:running(Bash: cat NOTE.txt)]\nagents=[cx\u{b7}proj@0:idle]\n";
        let d = recorded("codex", "tool-run", scene);
        let v = verify(d.path()).expect("verify");
        assert!(
            has(&v, Label::Fail, "after the CLI exited"),
            "{:?}",
            v.findings()
        );
    }

    #[test]
    fn a_real_drift_breadcrumb_in_the_scene_log_fails() {
        let breadcrumb = crate::test_capture::capture_logs(|| {
            crate::source::drift::missing_field("codex", "PreToolUse", "tool_name");
        });
        let d = recorded("codex", "tool-run", &format!("{breadcrumb}{CX_SCENE}"));
        let v = verify(d.path()).expect("verify");
        assert!(
            has(&v, Label::Fail, "drift breadcrumb"),
            "{:?}",
            v.findings()
        );
    }

    #[test]
    fn a_result_aimock_sees_for_a_profile_owing_one_is_stale() {
        let d = run_from("antigravity", "tool-run-hermetic", AG_SCENE);
        write_manifest(d.path(), "antigravity", |m| m.results_seen = 0);
        let v = verify(d.path()).expect("verify");
        assert_eq!(v.label(), Label::Pass, "{:?}", v.findings());
        write_manifest(d.path(), "antigravity", |m| m.results_seen = 1);
        let v = verify(d.path()).expect("verify");
        assert!(has(&v, Label::Stale, "result_unseen"), "{:?}", v.findings());
    }

    /// claude-code owing `Notification`, a hook its committed captures fire.
    fn owing_notification() -> Profile {
        Profile {
            not_yet: &["Notification"],
            live: None,
            daemon: None,
            ..*profile("claude-code").expect("profile")
        }
    }

    #[test]
    fn a_not_yet_hook_any_run_fires_is_stale() {
        let d = recorded("claude-code", "tool-run", CC_SCENE);
        let mut first = true;
        edit_hooks(d.path(), |mut v| {
            if std::mem::take(&mut first) {
                v["hook_event_name"] = "Notification".into();
            }
            Some(v)
        });
        let v = verify_source(&owing_notification(), &[d.path().to_path_buf()]).expect("verify");
        assert!(has(&v, Label::Stale, "Notification"), "{:?}", v.findings());
    }

    #[test]
    fn a_read_field_no_run_carries_fails_the_census() {
        let d = recorded("claude-code", "tool-run", CC_SCENE);
        edit_hooks(d.path(), |mut v| {
            if let Some(name) = v.as_object_mut().and_then(|o| o.remove("tool_name")) {
                v["toolName"] = name;
            }
            Some(v)
        });
        let v = verify_source(
            profile("claude-code").expect("profile"),
            &[d.path().to_path_buf()],
        )
        .expect("verify");
        assert!(
            has(&v, Label::Fail, "hook:PreToolUse /tool_name"),
            "{:?}",
            v.findings()
        );
    }

    /// Rewrite every `.jsonl` under `dir` with `from` spelled `to`.
    fn respell(dir: &Path, from: &str, to: &str) {
        for f in jsonl_files_under(dir) {
            let text = std::fs::read_to_string(&f).expect("read");
            std::fs::write(&f, text.replace(from, to)).expect("write");
        }
    }

    #[test]
    fn a_run_of_its_own_fixture_owes_no_value() {
        let d = recorded("codex", "tool-run", CX_SCENE);
        let v = verify_source(
            profile("codex").expect("profile"),
            &[d.path().to_path_buf()],
        )
        .expect("verify");
        assert!(
            !v.findings()
                .iter()
                .any(|f| f.1.contains("in a scenario fixture")),
            "{:?}",
            v.findings()
        );
    }

    #[test]
    fn a_value_upstream_renamed_fails_though_its_path_arrives() {
        let d = recorded("codex", "tool-run", CX_SCENE);
        respell(d.path(), "\"task_complete\"", "\"turn_complete\"");
        let v = verify_source(
            profile("codex").expect("profile"),
            &[d.path().to_path_buf()],
        )
        .expect("verify");
        assert!(
            has(&v, Label::Fail, "`task_complete`"),
            "{:?}",
            v.findings()
        );
    }

    /// A literal a fixture holds must arrive though an owed field path names it:
    /// codex owes fields under `tx:event_msg`, and its kind is still read.
    #[test]
    fn a_held_literal_an_owed_path_names_must_still_arrive() {
        let d = recorded("codex", "tool-run", CX_SCENE);
        respell(d.path(), "\"event_msg\"", "\"event_message\"");
        let v = verify_source(
            profile("codex").expect("profile"),
            &[d.path().to_path_buf()],
        )
        .expect("verify");
        assert!(
            has(&v, Label::Fail, "`event_msg` (codex.rs)"),
            "{:?}",
            v.findings()
        );
    }

    /// A copilot run against a baseline of its own recording: nothing New, until
    /// the run carries a type its decoder drops that the recording never did.
    #[test]
    fn a_type_a_run_drops_that_its_recording_never_did_is_new_and_passes() {
        let d = recorded("copilot", "tool-run", "");
        let v = verify(d.path()).expect("verify");
        assert!(!has(&v, Label::New, ""), "{:?}", v.findings());

        let transcript = crate::harness::capture_files_under("copilot", d.path())
            .into_iter()
            .find(|f| f.ends_with("events.jsonl"))
            .expect("a transcript");
        let mut text = std::fs::read_to_string(&transcript).expect("read");
        text.push_str("{\"type\":\"assistant.brand_new\",\"data\":{\"x\":\"y\"}}\n");
        std::fs::write(transcript, text).expect("write");
        let v = verify(d.path()).expect("verify");
        assert!(
            has(&v, Label::New, "`assistant.brand_new`"),
            "{:?}",
            v.findings()
        );
        assert!(
            Verdict::new(vec![(Label::New, String::new())]).passed(),
            "New never fails a run"
        );
        assert!(!Verdict::new(vec![(Label::Stale, String::new())]).passed());
    }

    /// The census files a meta file's fields under their own kind, never a
    /// transcript line's.
    #[test]
    fn a_meta_files_fields_are_their_own_kind() {
        let p = profile("claude-code").expect("profile");
        let reads = committed_reads(p).expect("the committed reads");
        assert!(reads.has(META, "/toolUseId"), "{:?}", reads.by_kind.keys());
        assert!(!reads.has(&format!("{TX}?"), "/toolUseId"));
    }

    /// A meta file value its decoder drops that the recording never did is New
    /// too: the run's meta files are judged as the recording's baseline holds them.
    /// A value it reads or breadcrumbs, an unknown `requestShape` among them, is
    /// kept by the strip and so never dropped; a type it never reads is.
    #[test]
    fn a_meta_file_value_a_run_drops_that_its_recording_never_did_is_new() {
        let p = profile("claude-code").expect("profile");
        let d = recorded("claude-code", "subagent", "");
        let files = crate::harness::capture_files_under("claude-code", d.path());
        let baseline = Dropped::of_files("claude-code", &files).expect("baseline");
        let new = || {
            let mut findings = Vec::new();
            new_types(p, d.path(), &baseline, &mut findings).expect("judge");
            Verdict::new(findings)
        };
        assert!(new().findings().is_empty(), "{:?}", new().findings());
        let metas: Vec<&PathBuf> = (files.iter())
            .filter(|f| f.to_string_lossy().ends_with(".meta.json"))
            .collect();
        assert!(!metas.is_empty(), "the recording holds its child's meta");
        for meta in metas {
            let mut v: Value =
                serde_json::from_str(&std::fs::read_to_string(meta).expect("read")).expect("json");
            v["type"] = "agent-meta".into();
            std::fs::write(meta, v.to_string()).expect("write");
        }
        let v = new();
        assert!(
            has(&v, Label::New, "/type: `agent-meta`"),
            "{:?}",
            v.findings()
        );
    }

    /// The blob is a 2.1.358 run's, its ids and text cut; in a line of a type a
    /// decoder reads, or in place of the line's own type, a new type is New.
    #[test]
    fn a_type_inside_a_line_of_a_type_no_decoder_names_is_not_new() {
        let p = profile("claude-code").expect("profile");
        let s = p.scenario("subagent-permission").expect("scenario");
        let baseline = dropped::baseline_of(p, s).expect("read").expect("recorded");
        let new_with = |line: &str| {
            let d = recorded("claude-code", "subagent-permission", "");
            let transcript = crate::harness::transcripts_in("claude-code", d.path())
                .into_iter()
                .next()
                .expect("a transcript");
            let mut text = std::fs::read_to_string(&transcript).expect("read");
            text.push_str(line);
            text.push('\n');
            std::fs::write(transcript, text).expect("write");
            let mut findings = Vec::new();
            new_types(p, d.path(), &baseline, &mut findings).expect("judge");
            findings
        };
        let blob = r#"{"type":"api-request-blob","sessionId":"s","hash":"h","message":{"role":"user","content":[{"tool_use_id":"toolu_TN62AfantT_SFg-o","type":"tool_result","content":[{"type":"text","text":"Async agent launched successfully."}]}]}}"#;
        assert_eq!(new_with(blob), vec![]);
        for ty in ["user", "assistant"] {
            let line = format!(
                r#"{{"type":"{ty}","timestamp":"2026-12-30T22:23:47.680Z","message":{{"role":"{ty}","content":[{{"type":"brand_new"}}]}}}}"#
            );
            let v = Verdict::new(new_with(&line));
            assert!(
                has(&v, Label::New, "/message/content/*/type: `brand_new`"),
                "{ty}: {:?}",
                v.findings()
            );
        }
        let v = Verdict::new(new_with(
            &blob.replace("api-request-blob", "api-request-new"),
        ));
        assert!(
            has(&v, Label::New, "/type: `api-request-new`"),
            "{:?}",
            v.findings()
        );
    }

    /// A key a fixture holds, blank or not, must arrive: grok's `subagentType`
    /// is held only blank, so no value census would see it renamed.
    #[test]
    fn a_key_upstream_renamed_fails_though_its_value_was_blank() {
        let d = recorded("grok", "subagent", GK_DELEGATE_SCENE);
        respell(d.path(), "\"subagentType\"", "\"subagentKind\"");
        let v = verify_source(profile("grok").expect("profile"), &[d.path().to_path_buf()])
            .expect("verify");
        assert!(has(&v, Label::Fail, "`subagentType`"), "{:?}", v.findings());
    }

    /// An owed literal is Stale only where the runs would keep it once stripped:
    /// the census at rest judges stripped fixtures, so a run's raw bytes alone
    /// would hold the profile at Stale with no way out.
    #[test]
    fn an_owed_literal_is_stale_only_where_the_strip_keeps_it() {
        let census = |source: &str, owed: &'static &'static str, edit: &dyn Fn(&Path)| {
            let p = Profile {
                not_yet_literals: std::slice::from_ref(owed),
                live: None,
                daemon: None,
                ..*profile(source).expect("profile")
            };
            let d = recorded(source, "tool-run", "");
            edit(d.path());
            let v = verify_source(&p, &[d.path().to_path_buf()]).expect("verify");
            has(&v, Label::Stale, &format!("`{owed}`"))
        };
        // A codex turn end the strip keeps.
        assert!(census("codex", &"turn_aborted", &|d| {
            respell(d, "\"task_complete\"", "\"turn_aborted\"");
        }));
        // An agy step whose line decodes to nothing, so nothing of it stays.
        assert!(!census("antigravity", &"USER_INPUT", &|d| {
            let t = jsonl_files_under(d)
                .into_iter()
                .find(|f| f.ends_with("transcript.jsonl"))
                .expect("a transcript");
            let text = std::fs::read_to_string(&t).expect("read");
            std::fs::write(
                &t,
                format!("{{\"step_index\":9,\"type\":\"USER_INPUT\"}}\n{text}"),
            )
            .expect("write");
        }));
    }

    #[test]
    fn a_not_yet_field_a_run_carries_is_stale() {
        // tool-run's script gives its reply a cache write.
        let d = recorded("claude-code", "tool-run", CC_SCENE);
        let owing = Profile {
            not_yet_fields: &[("tx:assistant", "/message/usage/cache_creation_input_tokens")],
            live: None,
            daemon: None,
            ..*profile("claude-code").expect("profile")
        };
        let v = verify_source(&owing, &[d.path().to_path_buf()]).expect("verify");
        assert!(
            has(
                &v,
                Label::Stale,
                "tx:assistant /message/usage/cache_creation_input_tokens"
            ),
            "{:?}",
            v.findings()
        );
    }

    #[test]
    fn a_stamped_payload_drops_its_top_level_shim_stamps_only() {
        use crate::source::decoder::PID_STAMP;
        let v =
            serde_json::json!({FORWARDED_AT_STAMP: 5, PID_STAMP: 7, "_x": 3, "a": {PID_STAMP: 1}});
        assert_eq!(leaves(&v, true), ["/_x", "/a/_pid"]);
        assert_eq!(leaves(&v, false).len(), 4);
    }

    fn fields(kinds: &[(&str, &[&str])], units: &[&[&str]]) -> Fields {
        let set = |paths: &[&str]| {
            paths
                .iter()
                .map(|p| (*p).to_owned())
                .collect::<BTreeSet<_>>()
        };
        Fields {
            by_kind: kinds
                .iter()
                .map(|(k, p)| ((*k).to_owned(), set(p)))
                .collect(),
            units: units.iter().map(|u| set(u)).collect(),
            values: BTreeMap::new(),
            keys: BTreeSet::new(),
        }
    }

    #[test]
    fn the_census_fails_a_read_field_not_carried_unless_owed_and_stales_one_carried() {
        let reads = fields(&[("hook:A", &["/x", "/owed", "/owed2"])], &[]);
        let carried = fields(&[("hook:A", &["/owed2"])], &[]);
        let owed = [("hook:A", "/owed"), ("hook:A", "/owed2")];
        let got = census(&reads, &carried, &[], &owed, "s");
        assert_eq!(
            got,
            [
                (Label::Stale, "hook:A /owed2 was carried: it leaves the profile's not_yet_fields".to_owned()),
                (Label::Fail, "hook:A /x: a decoder reads it in a committed capture, and no run of s carried it".to_owned()),
            ],
            "an owed field not carried is silent"
        );
    }

    #[test]
    fn a_committed_kind_no_run_produced_fails_unless_a_not_yet_hook() {
        let reads = fields(
            &[
                ("hook:B", &["/y"]),
                ("hook:C", &["/y"]),
                ("tx:event_msg", &["/y"]),
            ],
            &[],
        );
        let got = census(&reads, &Fields::default(), &["B"], &[], "s");
        assert_eq!(
            got,
            [
                (
                    Label::Fail,
                    "hook:C: a committed capture has it, and no run of s produced it".to_owned()
                ),
                (
                    Label::Fail,
                    "tx:event_msg: a committed capture has it, and no run of s produced it"
                        .to_owned()
                ),
            ],
            "the owed hook B is silent; a renamed or unharvested transcript kind is not"
        );
    }

    #[test]
    fn a_transcript_kind_no_run_produced_is_owed_through_every_field_it_reads() {
        let reads = fields(
            &[
                ("tx:title_change", &["/title"]),
                ("tx:title", &["/title", "/v"]),
                ("tx:bare", &[]),
            ],
            &[],
        );
        let owed = [("tx:title_change", "/title"), ("tx:title", "/title")];
        let got = census(&reads, &Fields::default(), &[], &owed, "s");
        let produced = |kind: &str| {
            (
                Label::Fail,
                format!("{kind}: a committed capture has it, and no run of s produced it"),
            )
        };
        assert_eq!(got, [produced("tx:bare"), produced("tx:title")]);
    }

    #[test]
    fn a_committed_hook_the_profile_owes_needs_no_run() {
        // A permission run fires it; a tool run doesn't.
        let owed = ["hook:Notification"];
        let d = recorded("claude-code", "tool-run", CC_SCENE);
        let v = verify_source(&owing_notification(), &[d.path().to_path_buf()]).expect("verify");
        assert!(
            !v.findings()
                .iter()
                .any(|f| owed.iter().any(|k| f.1.starts_with(&format!("{k}:")))),
            "{:?}",
            v.findings()
        );
    }

    #[test]
    fn a_line_the_strip_blanked_whole_adds_no_kind() {
        let p = profile("codex").expect("codex");
        let mut f = Fields::default();
        f.add(p, Path::new("rollout.jsonl"), &serde_json::json!({}), false);
        f.add(
            p,
            Path::new("rollout.jsonl"),
            &serde_json::json!({"type": ""}),
            false,
        );
        assert!(f.by_kind.is_empty() && f.units.is_empty(), "{f:?}");
    }

    #[test]
    fn a_suffix_literal_on_a_stripped_values_last_kept_text_line_arrived() {
        let p = profile("codex").expect("codex");
        let file = Path::new("rollout.jsonl");
        let line =
            |text: &str| serde_json::json!({"type": "response_item", "payload": {"input": text}});
        let (mut committed, mut carried, mut kept) =
            (Fields::default(), Fields::default(), Fields::default());
        committed.add(p, file, &line("y"), false);
        carried.add(p, file, &line("x\ny\nz"), true);
        kept.add(p, file, &line("y"), false);
        let population = BTreeSet::from([literals::Literal {
            module: "codex.rs".to_owned(),
            item: "ITEM".to_owned(),
            text: "y".to_owned(),
            how: literals::Match::Suffix,
        }]);
        let got = literal_census(p, &population, &committed, &carried, &kept);
        assert!(got.is_empty(), "{got:?}");
    }

    #[test]
    fn a_literal_a_run_line_carried_raw_arrived_though_the_strip_collapsed_the_line() {
        let p = profile("codex").expect("codex");
        let file = Path::new("rollout.jsonl");
        let line = |a: &str, b: &str| serde_json::json!({"type": "response_item", "payload": {"a": a, "b": b}});
        let (mut committed, mut carried) = (Fields::default(), Fields::default());
        committed.add(p, file, &line("kept", "renamed"), false);
        carried.add(p, file, &line("kept", "new"), true);
        let literal = |text: &str| literals::Literal {
            module: "codex.rs".to_owned(),
            item: "ITEM".to_owned(),
            text: text.to_owned(),
            how: literals::Match::Exact,
        };
        let population = BTreeSet::from([literal("kept"), literal("renamed")]);
        let got = literal_census(p, &population, &committed, &carried, &Fields::default());
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(got[0].1.contains("`renamed`"), "{got:?}");
    }

    #[test]
    fn an_untyped_committed_line_needs_one_run_line_carrying_all_its_reads() {
        let reads = fields(&[], &[&["/payload/cwd", "/payload/id"]]);
        let split = fields(&[], &[&["/payload/cwd"], &["/payload/id"]]);
        assert_eq!(
            census(&reads, &split, &[], &[], "s").len(),
            1,
            "two lines don't make one"
        );
        let whole = fields(&[], &[&["/payload/cwd", "/payload/id", "/payload/more"]]);
        assert!(census(&reads, &whole, &[], &[], "s").is_empty());
    }

    /// The reader an untyped line feeds reads transcript lines, so a run's meta
    /// file carrying its fields carries them to no reader of it.
    #[test]
    fn a_run_meta_file_carries_no_untyped_transcript_lines_reads() {
        let p = profile("claude-code").expect("profile");
        let untyped = serde_json::json!({"type": "", "cwd": "/w", "sessionId": "s"});
        let (mut reads, mut carried) = (Fields::default(), Fields::default());
        reads.add(p, Path::new("p/s1.jsonl"), &untyped, false);
        let meta = Path::new("p/s1/subagents/agent-a1.meta.json");
        carried.add(
            p,
            meta,
            &serde_json::json!({"cwd": "/w", "sessionId": "s"}),
            true,
        );
        let found = census(&reads, &carried, &[], &[], "s");
        assert!(
            found.len() == 1 && found[0].1.contains("with no type"),
            "{found:?}"
        );
    }

    #[test]
    fn a_rollout_that_loses_its_cwd_fails_the_census() {
        // Every line: codex's head scan takes the first `payload.cwd` it finds.
        let d = recorded("codex", "tool-run", CX_SCENE);
        for t in jsonl_files_under(d.path())
            .into_iter()
            .filter(|f| !is_hook_payloads(f))
        {
            let text = std::fs::read_to_string(&t).expect("read");
            let out: Vec<String> = text
                .lines()
                .map(|l| {
                    let mut v: Value = serde_json::from_str(l).expect("json");
                    if let Some(payload) = v["payload"].as_object_mut() {
                        payload.remove("cwd");
                    }
                    v.to_string()
                })
                .collect();
            std::fs::write(&t, out.join("\n") + "\n").expect("write");
        }
        let v = verify_source(
            profile("codex").expect("profile"),
            &[d.path().to_path_buf()],
        )
        .expect("verify");
        assert!(
            has(&v, Label::Fail, "with no type reads"),
            "{:?}",
            v.findings()
        );
    }

    #[test]
    fn a_leaf_is_blank_exactly_where_the_probe_neutralizes() {
        let v = serde_json::json!({
            "s": "x", "n": 1, "f": 0.0, "b": true, "a": [{"k": "y"}], "l/m": "z", "z": null
        });
        let got: BTreeSet<String> = leaves(&v, false).into_iter().collect();
        let want: BTreeSet<String> = ["/s", "/n", "/f", "/b", "/a/*/k", "/l~1m"]
            .into_iter()
            .map(String::from)
            .collect();
        assert_eq!(got, want, "0.0 is a value: the probe neutralizes it to 0");
        // What the probe writes over each leaf is blank to the census.
        for (_, x) in v.as_object().expect("an object") {
            if let Some(blank) = blank_of(x) {
                assert!(leaves(&blank, false).is_empty(), "{blank}");
            }
        }
    }
}
