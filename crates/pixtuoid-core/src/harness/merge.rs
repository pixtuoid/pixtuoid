//! One session's two streams folded in every order they can reach the reducer
//! in: a hook at its forwarded-at stamp
//! ([`FORWARDED_AT_STAMP`](crate::source::decoder::FORWARDED_AT_STAMP)), and a
//! transcript line no sooner than it was written and at most the watcher's
//! `DEFAULT_POLL_INTERVAL` after, behind every line above it, since the
//! watcher reads a file in order. A line's write stamp dates its write, or
//! for a line with none, the stamped lines around it do; one ahead of the
//! transcript's first stamp was written no sooner than the earliest stamp
//! either stream records. By the same stamps, [`calls_after_child_end`], a
//! corpus rule, folds a recorded run's every file to list the calls a child
//! makes once the reducer ended it, and [`write_windows`] dates a capture's
//! bytes.

use std::borrow::Borrow;
use std::collections::BTreeMap;
use std::ops::RangeInclusive;
use std::time::{Duration, SystemTime};

use serde_json::Value;

use super::reads::{Spelling, WRITE_STAMPS};
use super::{
    BreadcrumbSink, CASCADE_TICK, Decode, Delivered, Drive, Driven, FileKind, Fold, WireBody,
    WireLine,
};
use crate::source::DEFAULT_POLL_INTERVAL;
use crate::source::decoder::{FORWARDED_AT_STAMP, rfc3339_to_epoch};
use crate::state::{ActivityState, SceneState};
use crate::{AgentEvent, Transport};

/// One event a merge applied.
#[derive(Debug, Clone)]
pub struct Step {
    /// The stream its line rode.
    pub transport: Transport,
    /// Its line's index among its stream's non-blank lines, from 0. A
    /// transcript line is a read of its own, and its seed rides in with it.
    pub line: usize,
    /// When it reached the reducer.
    #[cfg(test)]
    at: SystemTime,
    /// The event.
    pub event: AgentEvent,
    /// Its agent's state once it applied; `None` with no slot to hold it.
    pub state: Option<ActivityState>,
}

/// One order's fold.
#[derive(Debug)]
pub struct Merged {
    /// What the pipeline observed, its events in arrival order.
    pub driven: Driven,
    /// Each event as it applied.
    pub steps: Vec<Step>,
}

impl Merged {
    /// Its lines in the order they arrived, as each one's stream and index, a
    /// line's run of steps once.
    pub fn arrivals(&self) -> Vec<(Transport, usize)> {
        let mut lines: Vec<(Transport, usize)> =
            self.steps.iter().map(|s| (s.transport, s.line)).collect();
        lines.dedup();
        lines
    }
}

/// A line `read` delivered events for, its seed alone included, and when its
/// CLI wrote it: no sooner than `at`, and no later than `until`'s stamp allows.
#[derive(Debug)]
struct Written {
    line: usize,
    at: SystemTime,
    /// The stamp that bounds its write from above, as `(until, within)`: the
    /// stamped write is exactly `until` when `within` is zero, else in
    /// `until..until + within`. Its own, else the next stamped line's, as a
    /// file is written in order; `None` past the file's last stamp.
    until: Option<(SystemTime, Duration)>,
    events: Vec<Delivered>,
}

/// Every order a session's two streams can reach the reducer in, each folded.
#[derive(Debug)]
pub struct Merges {
    hooks: Vec<Written>,
    transcript: Vec<Written>,
    /// For each transcript line, the fewest and the most hooks that can reach
    /// the reducer before it.
    bounds: Vec<(usize, usize)>,
    /// How many hooks precede each transcript line in the next order.
    next: Option<Vec<usize>>,
    /// What decoding counted, which every order shares.
    decoded: Driven,
    /// The last order folded, kept so the next resumes where they part.
    trail: Trail,
}

/// An order's fold, with a [`Mark`] after each of its transcript lines: the
/// odometer moves the later lines fastest, so most orders share all but their
/// tail with the one before, which is folded once instead of once per order.
#[derive(Debug, Default)]
struct Trail {
    order: Vec<usize>,
    marks: Vec<Mark>,
    steps: Vec<Step>,
}

/// The fold just past one transcript line, and how much of the trail it had.
#[derive(Debug)]
struct Mark {
    fold: Fold,
    steps: usize,
    last: SystemTime,
    taken: usize,
}

impl Drive {
    /// Every order `hooks` and this transcript's `lines` can reach the reducer
    /// in ([`Merges`]); `None` for a drive of hooks alone, of records, or of a
    /// source whose transcript carries no write stamp (`reads::WRITE_STAMPS`).
    ///
    /// # Panics
    ///
    /// As [`Fold::feed`].
    pub fn merges<S: Borrow<WireLine>>(&self, hooks: &[S], lines: &[S]) -> Option<Merges> {
        let Decode::Transcript {
            source,
            records: false,
            ..
        } = &self.decode
        else {
            return None;
        };
        let stamp = Stamp::of(source, FileKind::Session)?;
        let mut decoded = Driven::empty();
        // Each line arrives alone, so it is a read of its own.
        let (own, mut fold) = (self.own_agent(), Fold::default());
        fold.hold_read(self, hooks.iter().chain(lines).map(|l| &l.borrow().vouch));
        let read =
            |line: &WireLine, events| fold.deliver(self, own, &[Some(line.as_str())], events);
        let sink = BreadcrumbSink::default();
        let (hooks, transcript) = tracing::subscriber::with_default(sink.clone(), || {
            let hooks = written(
                &Decode::Hooks,
                hooks,
                |_, e| e.into_iter().map(Delivered::Wire).collect(),
                &mut decoded,
                |v| Stamp::ForwardedAt.read(v),
                None,
            );
            let transcript = written(
                &self.decode,
                lines,
                read,
                &mut decoded,
                |v| stamp.read(v),
                hooks.iter().map(|h| h.at).min(),
            );
            (hooks, transcript)
        });
        decoded.breadcrumbs = sink.take();
        let bounds = bounds(&hooks, &transcript);
        let next = first_order(&bounds);
        Some(Merges {
            hooks,
            transcript,
            bounds,
            next,
            decoded,
            trail: Trail::default(),
        })
    }
}

/// The earliest instant `v`, spelled as `spelling`, admits for its write, and
/// how long after it the write could have been.
fn stamp_of(v: &Value, spelling: Spelling) -> Option<(Duration, Duration)> {
    match spelling {
        Spelling::Rfc3339 => Some((rfc3339_to_epoch(v.as_str()?)?, Duration::ZERO)),
        Spelling::Rfc3339Secs => {
            let second = Duration::from_secs(1);
            let at = rfc3339_to_epoch(v.as_str()?)?.checked_sub(second)?;
            Some((at, 2 * second))
        }
    }
}

/// The stamp a file's every unit says when it was written by.
#[derive(Clone, Copy)]
pub(super) enum Stamp {
    /// A hook payload's [`FORWARDED_AT_STAMP`], in milliseconds.
    ForwardedAt,
    /// Its source's write stamp ([`WRITE_STAMPS`]).
    Written(&'static str, Spelling),
}

impl Stamp {
    /// A `kind` file of `source`'s; `None` for any but hook payloads where
    /// `source` has no write stamp.
    fn of(source: &str, kind: FileKind) -> Option<Self> {
        if kind == FileKind::Hooks {
            return Some(Self::ForwardedAt);
        }
        let &(_, key, spelling) = WRITE_STAMPS.iter().find(|(s, ..)| *s == source)?;
        Some(Self::Written(key, spelling))
    }

    /// A capture's `file` of `source`'s, by the drive that reads it
    /// ([`Drive::for_file`]).
    pub(super) fn of_file(source: &str, file: &std::path::Path) -> Option<Self> {
        Drive::for_file(source, file).and_then(|d| Self::of(source, d.kind()))
    }

    /// The top-level key it rides.
    pub(super) fn key(self) -> &'static str {
        match self {
            Self::ForwardedAt => FORWARDED_AT_STAMP,
            Self::Written(key, _) => key,
        }
    }

    /// When unit `v` says it was written, as [`stamp_of`].
    fn read(self, v: &Value) -> Option<(Duration, Duration)> {
        let stamp = v.get(self.key())?;
        match self {
            Self::ForwardedAt => Some((Duration::from_millis(stamp.as_u64()?), Duration::ZERO)),
            Self::Written(_, spelling) => stamp_of(stamp, spelling),
        }
    }
}

/// The instants each unit ([`wire_units`](super::wire_units)) of a `source`
/// capture's `file` could have been written at, by the stamp
/// [`calls_after_child_end`] orders it by; a unit with none names none.
///
/// # Errors
///
/// If `file` can't be read.
pub fn write_windows(
    source: &str,
    file: &std::path::Path,
) -> std::io::Result<Vec<RangeInclusive<SystemTime>>> {
    let Some(stamp) = Stamp::of_file(source, file) else {
        return Ok(Vec::new());
    };
    Ok((super::captures::json_units(source, file)?.iter())
        .filter_map(|v| stamp.read(v))
        .map(|(since, within)| {
            let at = SystemTime::UNIX_EPOCH + since;
            at..=at + within
        })
        .collect())
}

/// `lines`' lines `read` delivers events for, each stamped by `stamp` and
/// counted in `d`. A line with no stamp of its own was written between the
/// stamped lines around it, and one ahead of the file's first stamp no sooner
/// than the earlier of that stamp and `other_earliest`, the other stream's
/// earliest stamp (`None` for the hooks, which are read first).
fn written<S: Borrow<WireLine>>(
    decode: &Decode,
    lines: &[S],
    mut read: impl FnMut(&WireLine, Vec<AgentEvent>) -> Vec<Delivered>,
    d: &mut Driven,
    stamp: impl Fn(&Value) -> Option<(Duration, Duration)>,
    other_earliest: Option<SystemTime>,
) -> Vec<Written> {
    let mut out = Vec::new();
    let mut stamps = Vec::new();
    let mut at = SystemTime::UNIX_EPOCH;
    let lines = lines
        .iter()
        .map(Borrow::borrow)
        .filter(|l| !l.as_str().trim().is_empty());
    for (index, line) in lines.enumerate() {
        let mut own = None;
        let parsed = |v: &Value| {
            own = stamp(v).map(|(since, within)| (SystemTime::UNIX_EPOCH + since, within));
        };
        let decoded = decode.line(Some(line.as_str()), d, parsed);
        stamps.push(own);
        if let Some((stamped, _)) = own {
            at = stamped;
        }
        let Some(events) = decoded else {
            continue;
        };
        let events = read(line, events);
        if !events.is_empty() {
            out.push(Written {
                line: index,
                at,
                until: own,
                events,
            });
        }
    }
    let mut next = None;
    let mut next_after = vec![None; stamps.len()];
    for (index, own) in stamps.iter().enumerate().rev() {
        next_after[index] = next;
        next = own.or(next);
    }
    // Never at the epoch, which would age the slot first sight registers past
    // every stale threshold by the next arrival: a reap production never makes.
    let first = stamps.iter().flatten().map(|&(at, _)| at).next();
    let floor = first.into_iter().chain(other_earliest).min();
    for w in &mut out {
        w.until = w.until.or(next_after[w.line]);
        w.at = floor.map_or(w.at, |floor| w.at.max(floor));
    }
    out
}

/// For each transcript line, the fewest and the most `hooks` that can precede
/// it: every hook stamped before it was written does, none stamped past the
/// poll interval after it can, and neither bound may break the file's order.
fn bounds(hooks: &[Written], transcript: &[Written]) -> Vec<(usize, usize)> {
    let mut out: Vec<(usize, usize)> = transcript
        .iter()
        .map(|t| {
            let most = t.until.map_or(hooks.len(), |(until, within)| {
                let latest = until + within + DEFAULT_POLL_INTERVAL;
                let reachable =
                    |h: &&Written| h.at < latest || (within.is_zero() && h.at == latest);
                hooks.iter().filter(reachable).count()
            });
            (hooks.iter().filter(|h| h.at < t.at).count(), most)
        })
        .collect();
    for i in 1..out.len() {
        out[i].0 = out[i].0.max(out[i - 1].0);
    }
    for i in (1..out.len()).rev() {
        out[i - 1].1 = out[i - 1].1.min(out[i].1);
    }
    out
}

/// The order with every transcript line as early as `bounds` let it be, `None`
/// when they admit none.
fn first_order(bounds: &[(usize, usize)]) -> Option<Vec<usize>> {
    bounds
        .iter()
        .all(|(lo, hi)| lo <= hi)
        .then(|| bounds.iter().map(|&(lo, _)| lo).collect())
}

impl Merges {
    /// The order after `order`, as an odometer counts: the last line that can
    /// move one hook later does, and every line after it goes back to its
    /// earliest.
    fn after(&self, order: &[usize]) -> Option<Vec<usize>> {
        let mut next = order.to_vec();
        let k = (0..next.len())
            .rev()
            .find(|&k| next[k] < self.bounds[k].1)?;
        next[k] += 1;
        for j in k + 1..next.len() {
            next[j] = next[j - 1].max(self.bounds[j].0);
        }
        Some(next)
    }

    /// `order` folded: each line at the earliest instant it can arrive there,
    /// resumed from the last order's [`Mark`] before the first line whose
    /// hooks differ.
    fn folded(&mut self, order: &[usize]) -> Merged {
        let trail = &mut self.trail;
        let shared = (trail.order.iter().zip(order))
            .take_while(|(a, b)| a == b)
            .count();
        trail.marks.truncate(shared);
        let (mut fold, mut last, mut taken) = match trail.marks.last() {
            Some(mark) => {
                trail.steps.truncate(mark.steps);
                (mark.fold.clone(), mark.last, mark.taken)
            }
            None => {
                trail.steps.clear();
                let fold = Fold {
                    driven: Driven {
                        lines: self.decoded.lines,
                        unparseable: self.decoded.unparseable,
                        decode_errors: self.decoded.decode_errors.clone(),
                        ..Driven::empty()
                    },
                    ..Fold::default()
                };
                (fold, SystemTime::UNIX_EPOCH, 0)
            }
        };
        // Each line at its arrival instant, never `Fold::feed`'s cascade tick
        // after each event: that tick runs `CASCADE_TICK` on, firing any b1
        // cascade whose `B1_CASCADE_GRACE` the other transport's next arrival
        // lands inside.
        for (t, &before) in self.transcript.iter().zip(order).skip(shared) {
            for h in self.hooks.get(taken..before).unwrap_or_default() {
                arrive(&mut fold, &mut trail.steps, &mut last, Transport::Hook, h);
            }
            taken = taken.max(before);
            arrive(&mut fold, &mut trail.steps, &mut last, Transport::Jsonl, t);
            trail.marks.push(Mark {
                fold: fold.clone(),
                steps: trail.steps.len(),
                last,
                taken,
            });
        }
        for h in self.hooks.get(taken..).unwrap_or_default() {
            arrive(&mut fold, &mut trail.steps, &mut last, Transport::Hook, h);
        }
        fold.tick(last + CASCADE_TICK);
        trail.order = order.to_vec();
        // A fold applies decoded events and logs no drift: decoding's
        // breadcrumbs are every order's.
        let mut driven = fold.finish();
        driven.breadcrumbs = self.decoded.breadcrumbs.clone();
        Merged {
            driven,
            steps: trail.steps.clone(),
        }
    }
}

/// One state a prefix of some order leaves.
#[derive(Clone)]
struct Reached<S> {
    fold: Fold,
    last: SystemTime,
    seen: S,
    /// The first prefix found to leave it.
    order: Vec<(Transport, usize)>,
}

/// The states that prefixes of the same lines leave, by their scene's `Debug`
/// text, so a new one is compared only with those it can equal.
type Cell<S> = BTreeMap<String, Vec<Reached<S>>>;

impl<S: Clone + PartialEq> Reached<S> {
    /// The state after `w`, joined to `cell` unless one there has its future.
    fn advance(
        &self,
        transport: Transport,
        w: &Written,
        cell: &mut Cell<S>,
        step: &mut impl FnMut(&mut S, &Step, &[(Transport, usize)]),
    ) {
        let (mut next, mut steps) = (self.clone(), Vec::new());
        arrive(&mut next.fold, &mut steps, &mut next.last, transport, w);
        next.order.push((transport, w.line));
        for s in &steps {
            step(&mut next.seen, s, &next.order);
        }
        // `folds_alike` passes over the rest, and it would be cloned at each step.
        next.fold.driven = Driven {
            scene: next.fold.driven.scene,
            ..Driven::empty()
        };
        // It only adds up, and no fold reads it.
        for slot in next.fold.driven.scene.agents.values_mut() {
            slot.running_ms = 0;
        }
        let alike = cell
            .entry(format!("{:?}", next.fold.driven.scene))
            .or_default();
        if !(alike.iter()).any(|r| r.seen == next.seen && r.fold.folds_alike(&next.fold)) {
            alike.push(next);
        }
    }
}

impl Merges {
    /// Folds each state the orders pass through once, not once per order
    /// through it: prefixes of the same lines whose folds fold alike and whose `S`
    /// are equal have one future. `step` takes each step into `S`, and `end` each
    /// state the orders end in, both with an order that leads there. A scene's
    /// `running_ms` reads 0.
    pub fn walk<S: Clone + Default + PartialEq>(
        self,
        mut step: impl FnMut(&mut S, &Step, &[(Transport, usize)]),
        mut end: impl FnMut(&S, &SceneState, &[(Transport, usize)]),
    ) {
        if self.next.is_none() {
            return;
        }
        let start = Reached {
            fold: Fold::default(),
            last: SystemTime::UNIX_EPOCH,
            seen: S::default(),
            order: Vec::new(),
        };
        // The states the transcript lines so far leave, by how many hooks came.
        let mut row: Vec<Cell<S>> = vec![Cell::new(); self.hooks.len() + 1];
        row[0].insert(String::new(), vec![start]);
        let bounds = self.bounds.iter().copied();
        let lines = self.transcript.iter().map(Some).chain([None]);
        for (line, (fewest, most)) in lines.zip(bounds.chain([(0, self.hooks.len())])) {
            for (taken, hook) in self.hooks.iter().enumerate().take(most) {
                let (before, after) = row.split_at_mut(taken + 1);
                for from in before[taken].values().flatten() {
                    from.advance(Transport::Hook, hook, &mut after[0], &mut step);
                }
            }
            let Some(line) = line else { break };
            let mut below = vec![Cell::new(); row.len()];
            for (from, to) in row.iter().zip(&mut below).take(most + 1).skip(fewest) {
                for from in from.values().flatten() {
                    from.advance(Transport::Jsonl, line, to, &mut step);
                }
            }
            row = below;
        }
        for mut last in row
            .pop()
            .into_iter()
            .flatten()
            .flat_map(|(_, states)| states)
        {
            last.fold.tick(last.last + CASCADE_TICK);
            end(&last.seen, &last.fold.driven.scene, &last.order);
        }
    }
}

/// `w` folded as `transport` delivered it, at the latest arrival yet: a line
/// read past a later-written one still lands after it.
fn arrive(
    fold: &mut Fold,
    steps: &mut Vec<Step>,
    last: &mut SystemTime,
    transport: Transport,
    w: &Written,
) {
    *last = (*last).max(w.at);
    fold.tick(*last);
    for delivered in &w.events {
        let event = delivered.event();
        fold.apply(transport, delivered.clone(), *last);
        steps.push(Step {
            transport,
            line: w.line,
            #[cfg(test)]
            at: *last,
            event: event.clone(),
            state: (fold.driven.scene.agents.get(&event.agent_id())).map(|s| s.state.clone()),
        });
    }
}

impl Iterator for Merges {
    type Item = Merged;

    fn next(&mut self) -> Option<Merged> {
        let order = self.next.take()?;
        self.next = self.after(&order);
        Some(self.folded(&order))
    }
}

/// Each call a recorded run's child makes once the reducer has ended it, by
/// the file and unit ([`wire_units`](super::wire_units)) that names it. The
/// run's `files` (`capture_files_under`), each with its bytes, fold through one
/// [`Fold`] unit by unit in the order their stamps (`Stamp`) say they
/// were written, one with none at its file's nearest stamp before it, or at its
/// first where none comes before. The reducer is the one authority on a
/// child's end, so a decoder's end at a stop a hook can veto, and an end its
/// source's `child_end_inference` draws for a child that runs on, are each
/// found by the calls the child goes on to make, until a unit shows it again
/// with none of its ended life's work. Two files' units that share a stamp,
/// or of which one has none, are no evidence of their order: a call counts
/// only after an end its own file brought, or one stamped before it.
///
/// # Errors
///
/// If a file is not UTF-8.
///
/// # Panics
///
/// As [`Fold::feed`].
pub fn calls_after_child_end(
    source: &str,
    files: &[(std::path::PathBuf, WireBody)],
) -> std::io::Result<Vec<String>> {
    use std::collections::{HashMap, HashSet};
    let mut units: Vec<(Option<Duration>, usize, usize, WireLine)> = Vec::new();
    // Each file with a decoder, by the drive that reads it.
    let mut drives = Vec::new();
    for (file, body) in files {
        let Some(drive) = Drive::for_file(source, file) else {
            continue;
        };
        let stamp = Stamp::of(source, drive.kind());
        let text = std::str::from_utf8(body.as_bytes())
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        let (mut first, mut last) = (None, None);
        let from = units.len();
        for (unit_ix, unit) in super::captures::wire_units(source, file, text)
            .into_iter()
            .enumerate()
        {
            let own = stamp
                .and_then(|s| s.read(&serde_json::from_str(unit).ok()?))
                .map(|(since, _)| since);
            first = first.or(own);
            last = own.or(last);
            let line = WireLine {
                line: unit.to_owned(),
                vouch: body.vouch.clone(),
            };
            units.push((last, drives.len(), unit_ix, line));
        }
        for unit in units[from..].iter_mut().filter(|u| u.0.is_none()) {
            unit.0 = first;
        }
        drives.push((file, drive.seeded()));
    }
    units.sort_by_key(|(stamp, ix, unit_ix, _)| (stamp.is_none(), *stamp, *ix, *unit_ix));
    let mut fold = Fold::default();
    let mut at = SystemTime::UNIX_EPOCH;
    // Each child the reducer ended in its current life, by the file and stamp
    // of the unit it first stood ended at, as a later end never stands in for
    // the first.
    let mut ended: HashMap<crate::AgentId, (usize, Option<Duration>)> = HashMap::new();
    let mut found = Vec::new();
    for (stamp, ix, unit_ix, unit) in units {
        let (file, drive) = &drives[ix];
        if let Some(stamp) = stamp {
            at = at.max(SystemTime::UNIX_EPOCH + stamp);
        }
        let shown = |d: &Driven, child: &crate::AgentId| {
            (d.scene.agents.get(child)).is_some_and(|s| s.exiting_at.is_none())
        };
        let hidden: HashSet<_> = (ended.keys())
            .filter(|child| !shown(fold.driven(), child))
            .copied()
            .collect();
        let seen = fold.driven().events.len();
        fold.feed(drive, [unit], at);
        let driven = fold.driven();
        let (mut worked, mut slotless) = (HashSet::new(), Vec::new());
        for event in &driven.events[seen..] {
            // A turn's traffic is the work of the life the child is in, but for
            // the start of a turn, which opens its next (`AttemptKind::NextTurn`).
            if event.is_turn_traffic() && !matches!(event, AgentEvent::TurnStart { .. }) {
                worked.insert(event.agent_id());
            }
            let (agent_id, call) = match event {
                // The reducer drops each later call of a child it ends before
                // holding a slot for it.
                AgentEvent::SessionEnd {
                    agent_id,
                    as_child: true,
                } if !driven.scene.agents.contains_key(agent_id) => {
                    slotless.push(*agent_id);
                    continue;
                }
                AgentEvent::ToolUseStart {
                    agent_id,
                    tool_use_id,
                    ..
                } => (agent_id, tool_use_id.as_deref()),
                AgentEvent::ToolUsePending {
                    agent_id,
                    tool_use_id,
                    ..
                } => (agent_id, Some(tool_use_id.as_str())),
                _ => continue,
            };
            let after = |&(end_ix, end): &(usize, Option<Duration>)| {
                end_ix == ix || end.zip(stamp).is_some_and(|(end, call)| end < call)
            };
            if ended.get(agent_id).is_some_and(after) {
                let name = file.file_name().unwrap_or_default();
                found.push(format!(
                    "{} unit {}: the child's call {call:?} after its own end",
                    name.to_string_lossy(),
                    unit_ix + 1
                ));
            }
        }
        // The unit that shows a hidden child again starts its next life unless
        // it carries the child's work too: reasonix leads a child's tool and
        // ask hooks with a start that only registers it.
        ended.retain(|child, _| {
            !hidden.contains(child) || !shown(driven, child) || worked.contains(child)
        });
        let exiting = (driven.scene.agents.values())
            .filter(|s| s.parent_id.is_some() && s.exiting_at.is_some())
            .map(|s| s.agent_id);
        for child in exiting.chain(slotless) {
            ended.entry(child).or_insert((ix, stamp));
        }
    }
    // A hook that announces a call before it starts states both of one call.
    found.dedup();
    Ok(found)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use serde_json::json;

    use super::*;
    use crate::harness::HOOK_PAYLOADS;

    const SESSION: &str = "019e7762-9ded-7e33-8e5c-3b1c8f6f0a01";

    fn rollout() -> String {
        format!("/h/.codex/sessions/2026/10/27/rollout-2026-10-27T04-47-02-{SESSION}.jsonl")
    }

    fn drive() -> Drive {
        Drive::transcript("codex", &rollout())
            .expect("codex has a transcript")
            .seeded()
    }

    /// The RFC 3339 spelling of `ms` after the epoch.
    fn iso(ms: u64) -> String {
        const DAY_MS: u64 = 86_400_000;
        assert!(ms < DAY_MS, "a day is all these tests span");
        let (s, ms) = (ms / 1000, ms % 1000);
        format!(
            "1970-01-01T{:02}:{:02}:{:02}.{ms:03}Z",
            s / 3600,
            s / 60 % 60,
            s % 60
        )
    }

    fn hook(event: &str, ms: u64) -> WireLine {
        WireLine::unchecked(
            json!({
                "_pixtuoid_source": "codex",
                "hook_event_name": event,
                "session_id": SESSION,
                "cwd": "/repo",
                "tool_name": "Bash",
                "tool_input": {"command": "ls"},
                "tool_use_id": "call_1",
                FORWARDED_AT_STAMP: ms,
            })
            .to_string(),
        )
    }

    fn call(ms: u64) -> WireLine {
        WireLine::unchecked(
            json!({
                "timestamp": iso(ms),
                "type": "response_item",
                "payload": {"type": "function_call", "name": "exec_command",
                            "arguments": "{\"cmd\":\"ls\"}", "call_id": "call_1"},
            })
            .to_string(),
        )
    }

    fn output(ms: u64) -> WireLine {
        WireLine::unchecked(
            json!({
                "timestamp": iso(ms),
                "type": "response_item",
                "payload": {"type": "function_call_output", "call_id": "call_1", "output": "ok"},
            })
            .to_string(),
        )
    }

    /// `line` with no stamp of its own.
    fn unstamped(line: &WireLine) -> WireLine {
        let mut line: Value = serde_json::from_str(line.as_str()).expect("json");
        line.as_object_mut().expect("a line").remove("timestamp");
        WireLine::unchecked(line.to_string())
    }

    /// Each order's [`Merged::arrivals`].
    fn orders(merges: Merges) -> Vec<Vec<(Transport, usize)>> {
        merges.map(|m| m.arrivals()).collect()
    }

    const H: Transport = Transport::Hook;
    const J: Transport = Transport::Jsonl;

    #[test]
    fn a_transcript_line_reaches_the_reducer_after_every_hook_stamped_before_it_was_written() {
        let hooks = [hook("SessionStart", 1_000), hook("PreToolUse", 3_000)];
        let lines = [call(2_000)];
        let merges = drive().merges(&hooks, &lines).expect("codex merges");
        assert_eq!(
            orders(merges),
            [vec![(H, 0), (J, 0), (H, 1)], vec![(H, 0), (H, 1), (J, 0)],]
        );
    }

    #[test]
    fn a_transcript_line_reaches_the_reducer_within_the_poll_interval() {
        let deadline = u64::try_from(DEFAULT_POLL_INTERVAL.as_millis()).expect("ms") + 1_000;
        let lines = [call(1_000)];
        let orders_with = |pre_use: u64| {
            let hooks = [hook("SessionStart", 1_000), hook("PreToolUse", pre_use)];
            orders(drive().merges(&hooks, &lines).expect("codex merges"))
        };
        assert_eq!(
            orders_with(deadline + 1),
            [vec![(J, 0), (H, 0), (H, 1)], vec![(H, 0), (J, 0), (H, 1)],],
            "a tie may go either way, and a hook past the interval never precedes it"
        );
        assert_eq!(
            orders_with(deadline),
            [
                vec![(J, 0), (H, 0), (H, 1)],
                vec![(H, 0), (J, 0), (H, 1)],
                vec![(H, 0), (H, 1), (J, 0)],
            ],
            "the interval's last instant is in it"
        );
    }

    #[test]
    fn only_an_exact_stamps_deadline_admits_a_hook() {
        let written = |at: SystemTime, within| Written {
            line: 0,
            at,
            until: Some((at, within)),
            events: Vec::new(),
        };
        /// Not 1 ns: Windows' `SystemTime` counts 100 ns intervals and drops a
        /// smaller step
        /// (<https://github.com/rust-lang/rust/blob/1.100.0/library/std/src/sys/pal/windows/time.rs#L9-L15>).
        const TICK: Duration = Duration::from_micros(1);
        for (within, last_in) in [
            (Duration::ZERO, Duration::ZERO),
            (Duration::from_secs(1), TICK),
        ] {
            let line = written(SystemTime::UNIX_EPOCH + Duration::from_secs(1), within);
            let deadline = line.at + within + DEFAULT_POLL_INTERVAL;
            let hooks = [deadline - last_in, deadline - last_in + TICK]
                .map(|at| written(at, Duration::ZERO));
            assert_eq!(bounds(&hooks, &[line]), [(0, 1)], "{within:?}");
        }
    }

    /// A line with no stamp of its own was written between the stamped lines
    /// around it, so a hook stamped before the next one may precede it.
    #[test]
    fn an_unstamped_line_may_follow_a_hook_stamped_before_the_next_stamp() {
        let poll = u64::try_from(DEFAULT_POLL_INTERVAL.as_millis()).expect("ms");
        // The first hook floors the line's earliest write; the second, past a
        // poll after it, can precede the line only through the next line's
        // stamp.
        let hooks = [
            hook("SessionStart", poll),
            hook("PreToolUse", 2 * poll + 500),
        ];
        let lines = [unstamped(&call(0)), output(2 * poll + 1_000)];
        let merges = drive().merges(&hooks, &lines).expect("codex merges");
        assert_eq!(
            orders(merges),
            [
                vec![(J, 0), (H, 0), (H, 1), (J, 1)],
                vec![(H, 0), (J, 0), (H, 1), (J, 1)],
                vec![(H, 0), (H, 1), (J, 0), (J, 1)],
            ]
        );
    }

    /// A stamped line bounds the unstamped line before it, whether or not it
    /// decodes to anything: a hook past its stamp's poll interval never
    /// precedes that line.
    #[test]
    fn a_stamped_line_with_no_events_still_bounds_the_unstamped_line_before_it() {
        let ms = |d: Duration| u64::try_from(d.as_millis()).expect("ms");
        let poll = ms(DEFAULT_POLL_INTERVAL);
        let stamped_at = poll;
        let eventless = WireLine::unchecked(json!({"timestamp": iso(stamped_at)}).to_string());
        let hooks = [
            hook("SessionStart", stamped_at + poll / 2),
            hook("PreToolUse", stamped_at + poll + poll / 2),
        ];
        let lines = [
            unstamped(&call(0)),
            eventless,
            output(stamped_at + 3 * poll),
        ];
        let merges = drive().merges(&hooks, &lines).expect("codex merges");
        assert_eq!(
            orders(merges),
            [
                vec![(J, 0), (H, 0), (H, 1), (J, 2)],
                vec![(H, 0), (J, 0), (H, 1), (J, 2)],
            ]
        );
    }

    /// A line ahead of the file's first stamp lands no sooner than the earliest
    /// stamp either stream records, never at the epoch, where the stale sweep
    /// would reap its slot.
    #[test]
    fn an_unstamped_head_line_lands_no_sooner_than_the_earliest_stamp_either_stream_records() {
        let earliest = crate::state::reducer::STALE_BLOCKED_TIMEOUT + DEFAULT_POLL_INTERVAL;
        let ms = u64::try_from(earliest.as_millis()).expect("ms");
        // The hook's stamp first, then the transcript's, with and without a
        // hook after it.
        for (hooks, first_stamp) in [
            (vec![hook("SessionStart", ms)], ms + 1_000),
            (vec![], ms),
            (vec![hook("SessionStart", ms + 500)], ms),
        ] {
            let lines = vec![unstamped(&call(0)), output(first_stamp)];
            let mut led = 0;
            for merged in drive().merges(&hooks, &lines).expect("codex merges") {
                let first = merged.steps.first().expect("a step");
                if (first.transport, first.line) == (J, 0) {
                    led += 1;
                    let at = SystemTime::UNIX_EPOCH + earliest;
                    assert_eq!(first.at, at, "{:?}", merged.arrivals());
                }
            }
            assert!(led > 0, "{hooks:?}: no order leads with the head line");
        }
    }

    /// A line past the file's last stamp was written at no instant the file
    /// bounds, so any hook may precede it.
    #[test]
    fn a_line_past_the_last_stamp_may_follow_every_hook() {
        let poll = u64::try_from(DEFAULT_POLL_INTERVAL.as_millis()).expect("ms");
        let hooks = [hook("SessionStart", poll), hook("PreToolUse", 3 * poll)];
        let lines = [call(poll), unstamped(&output(0))];
        let merges = drive().merges(&hooks, &lines).expect("codex merges");
        assert_eq!(
            orders(merges),
            [
                vec![(J, 0), (J, 1), (H, 0), (H, 1)],
                vec![(J, 0), (H, 0), (J, 1), (H, 1)],
                vec![(J, 0), (H, 0), (H, 1), (J, 1)],
                vec![(H, 0), (J, 0), (J, 1), (H, 1)],
                vec![(H, 0), (J, 0), (H, 1), (J, 1)],
            ]
        );
    }

    #[test]
    fn the_transcript_keeps_its_file_order() {
        let hooks = [hook("SessionStart", 500), hook("PostToolUse", 3_000)];
        let lines = [call(1_000), output(2_000)];
        let merges = drive().merges(&hooks, &lines).expect("codex merges");
        let got = orders(merges);
        assert_eq!(got.len(), 3, "{got:?}");
        for order in &got {
            let jsonl: Vec<usize> = order
                .iter()
                .filter(|(t, _)| *t == J)
                .map(|(_, l)| *l)
                .collect();
            assert_eq!(jsonl, [0, 1], "{order:?}");
        }
    }

    /// The walk loses no state an order ends in, invents none, and folds what
    /// orders share once.
    #[test]
    fn the_walk_ends_in_the_states_the_orders_end_in() {
        let hooks = [
            hook("SessionStart", 1_000),
            hook("PreToolUse", 2_000),
            hook("PostToolUse", 3_000),
        ];
        let lines = [call(1_500), output(2_500)];
        let merges = || drive().merges(&hooks, &lines).expect("codex merges");
        let (mut ends, mut steps) = (BTreeSet::new(), 0);
        for mut merged in merges() {
            steps += merged.steps.len();
            for slot in merged.driven.scene.agents.values_mut() {
                slot.running_ms = 0;
            }
            ends.insert(format!("{:?}", merged.driven.scene));
        }
        let (mut walked, mut taken) = (BTreeSet::new(), 0);
        merges().walk(
            |(): &mut (), _, _| taken += 1,
            |(), scene, _| {
                walked.insert(format!("{scene:?}"));
            },
        );
        assert_eq!(walked, ends);
        assert!(ends.len() > 1, "the orders end in one state: {ends:?}");
        assert!(taken < steps, "{taken} steps walked of {steps}");
    }

    #[test]
    fn each_event_applies_on_its_lines_transport_when_that_line_arrives() {
        let hooks = [hook("SessionStart", 1_000), hook("PostToolUse", 3_000)];
        let lines = [call(2_000)];
        let merged: Vec<Merged> = drive()
            .merges(&hooks, &lines)
            .expect("codex merges")
            .collect();
        let last = merged.last().expect("an order");
        let hook = last
            .steps
            .iter()
            .find(|s| s.transport == H && s.line == 1)
            .expect("the second hook's step");
        assert_eq!(
            hook.at,
            SystemTime::UNIX_EPOCH + Duration::from_millis(3_000)
        );
        let late_call = last.steps.last().expect("a step");
        assert_eq!(late_call.transport, J);
        assert_eq!(
            late_call.at, hook.at,
            "a line arriving behind a hook arrives no sooner than it"
        );
        assert!(
            last.steps
                .iter()
                .any(|s| matches!(s.event, AgentEvent::SessionStart { .. }) && s.transport == J),
            "the seed rides in with the transcript's first line"
        );
        assert_eq!(last.driven.events.len(), last.steps.len());
    }

    /// The transcript lines whose steps a Jsonl `SessionStart` leads.
    fn led_by_a_start(merged: &Merged) -> Vec<usize> {
        let (mut led, mut last) = (Vec::new(), None);
        for s in merged.steps.iter().filter(|s| s.transport == J) {
            if last != Some(s.line) && matches!(s.event, AgentEvent::SessionStart { .. }) {
                led.push(s.line);
            }
            last = Some(s.line);
        }
        led
    }

    /// A seeded drive leads each transcript line that shows life with the
    /// watcher's registration: each line arrives alone, a read of its own.
    #[test]
    fn a_seeded_drive_registers_ahead_of_each_line_that_lives() {
        let (hooks, lines) = ([hook("SessionStart", 1_000)], [call(2_000), output(3_000)]);
        for merged in drive().merges(&hooks, &lines).expect("codex merges") {
            let registered = (led_by_a_start(&merged), merged.driven.seeds.len());
            assert_eq!(registered, (vec![0, 1], 2), "{:?}", merged.steps);
        }
    }

    /// An omp entry written `secs` into a minute, as the recorded ones are.
    fn omp_line(secs: u64, mut entry: Value) -> WireLine {
        entry["timestamp"] = json!(format!("2026-11-03T04:00:{secs:02}.000Z"));
        WireLine::unchecked(entry.to_string())
    }

    /// A line that ends its own session registers nothing, and a life after an
    /// end registers again.
    #[test]
    fn an_ending_line_registers_nothing_and_a_life_after_it_registers_again() {
        let drive = Drive::transcript("omp", "/h/.omp/agent/sessions/-repo/2026_s-1.jsonl")
            .expect("omp has a transcript")
            .seeded();
        let tool = |secs| {
            let call = json!({"type": "toolCall", "id": "call_1", "name": "read", "arguments": {}});
            let message = json!({"role": "assistant", "content": [call]});
            omp_line(
                secs,
                json!({"type": "message", "id": "m1", "message": message}),
            )
        };
        let end = |secs| {
            omp_line(
                secs,
                json!({"type": "custom", "id": "e1", "customType": "session_exit"}),
            )
        };
        let recordings = [
            (vec![tool(1), end(2), tool(3)], vec![0, 2], 2),
            (vec![end(1), tool(2)], vec![1], 1),
        ];
        for (lines, led, seeds) in recordings {
            for merged in drive.merges(&[], &lines).expect("omp merges") {
                let registered = (led_by_a_start(&merged), merged.driven.seeds.len());
                assert_eq!(registered, (led.clone(), seeds), "{:?}", merged.steps);
            }
        }
    }

    /// Only a seeded drive leads its merges with the watcher's registration:
    /// a transcript that carries its own start would get a duplicate.
    #[test]
    fn an_unseeded_drives_merges_carry_no_seed() {
        let unseeded = Drive::transcript("codex", &rollout()).expect("codex has a transcript");
        let (hooks, lines) = ([hook("SessionStart", 1_000)], [call(2_000)]);
        for merged in unseeded.merges(&hooks, &lines).expect("codex merges") {
            let seeds = (merged.steps.iter())
                .filter(|s| s.transport == J && matches!(s.event, AgentEvent::SessionStart { .. }));
            assert_eq!(seeds.count(), 0, "{:?}", merged.steps);
        }
    }

    #[test]
    fn a_whole_second_rfc3339_stamp_spans_a_second_either_side() {
        let (at, within) =
            stamp_of(&json!("2026-11-23T04:47:14Z"), Spelling::Rfc3339Secs).expect("a stamp");
        assert_eq!(at, Duration::from_secs(1_795_409_233));
        assert_eq!(within, Duration::from_secs(2));
        assert_eq!(
            stamp_of(&json!(1_795_409_234_u64), Spelling::Rfc3339Secs),
            None
        );
    }

    /// The shim (`pixtuoid-hook`) is the key's one writer, a crate this one
    /// cannot import from, so its own recorded output pins the spelling.
    #[test]
    fn a_recorded_payload_carries_the_forwarded_at_stamp_by_this_key() {
        let hooks = crate::harness::sources_root()
            .join("codex/fixtures/tool-run-hermetic")
            .join(crate::harness::HOOK_PAYLOADS);
        let text = std::fs::read_to_string(&hooks).expect("a recorded hook capture");
        for line in text.lines() {
            let v: Value = serde_json::from_str(line).expect("json");
            assert!(
                v[FORWARDED_AT_STAMP].as_u64().is_some_and(|ms| ms > 0),
                "{line}"
            );
        }
    }

    #[test]
    fn a_drive_of_hooks_alone_has_no_merge() {
        let none: [WireLine; 0] = [];
        assert!(Drive::hooks().merges(&none, &none).is_none());
    }

    /// A claude-code hook line at `ms` in the root `s1`, the child `a1`'s with
    /// `child`, its other fields from `with`.
    fn cc_hook(event: &str, ms: u64, child: bool, with: Value) -> Value {
        let mut v = json!({
            "_pixtuoid_source": "claude-code",
            "hook_event_name": event,
            "session_id": "s1",
            "cwd": "/p",
            FORWARDED_AT_STAMP: ms,
        });
        if child {
            v["agent_id"] = "a1".into();
        }
        for (k, x) in with.as_object().into_iter().flatten() {
            v[k] = x.clone();
        }
        v
    }

    fn cc_child_call(ms: u64) -> Value {
        let call = json!({"tool_name": "Read", "tool_input": {}, "tool_use_id": "t1"});
        cc_hook("PreToolUse", ms, true, call)
    }

    fn cc_child_start(ms: u64) -> Value {
        cc_hook("SubagentStart", ms, true, json!({}))
    }

    /// The corpus rule's findings over a claude-code run whose child starts
    /// before anything else: the root's transcript `s1.jsonl` then the hooks,
    /// each its units one per line.
    fn cc_found(transcript: Vec<Value>, hooks: Vec<Value>) -> Vec<String> {
        let hooks = [vec![cc_child_start(500)], hooks].concat();
        let text = |units: Vec<Value>| units.iter().map(|u| format!("{u}\n")).collect();
        let files = [("s1.jsonl", text(transcript)), (HOOK_PAYLOADS, text(hooks))];
        calls_over("claude-code", &files)
    }

    /// The corpus rule's findings over a `source` run of `files`, each
    /// `(path, text)`.
    fn calls_over(source: &str, files: &[(&str, String)]) -> Vec<String> {
        let files: Vec<_> = (files.iter())
            .map(|(name, text)| (name.into(), WireBody::unchecked(text.clone().into_bytes())))
            .collect();
        calls_after_child_end(source, &files).expect("UTF-8")
    }

    /// The child `a1`'s notice on its root's transcript, written at `ms`.
    fn cc_notice(ms: u64) -> Value {
        json!({"type": "user", "timestamp": iso(ms),
            "origin": {"kind": "task-notification", "producer": "session-task"},
            "message": {"role": "user", "content":
                "<task-notification>\n<task-id>a1</task-id>\n<status>completed</status>\n</task-notification>"}})
    }

    #[test]
    fn a_child_call_after_its_notice_is_found() {
        let found = cc_found(vec![cc_notice(1000)], vec![cc_child_call(2000)]);
        assert_eq!(
            found,
            [format!(
                "{HOOK_PAYLOADS} unit 2: the child's call Some(\"t1\") after its own end"
            )]
        );
    }

    /// copilot's row ends a child once the call that ran it returns
    /// (`ChildEndInference::TaskDrain`), so a call its child makes after that
    /// return, as one a CLI runs on in the background would, is found.
    #[test]
    fn a_child_call_after_the_end_its_row_infers_is_found() {
        let line = |kind: &str, data: Value, child: bool| {
            let mut v = json!({"type": kind, "data": data});
            if child {
                v["agentId"] = "a1".into();
            }
            format!("{v}\n")
        };
        let call = |id: &str| {
            let data = json!({"toolCallId": id, "toolName": "view", "arguments": {}});
            line("tool.execution_start", data, true)
        };
        let dispatch = json!({"toolCallId": "d1", "toolName": "task", "arguments": {}});
        let d1 = json!({"toolCallId": "d1"});
        let events = [
            line("session.start", json!({"context": {"cwd": "/p"}}), false),
            line("tool.execution_start", dispatch, false),
            line("subagent.started", d1.clone(), true),
            call("t1"),
            line("tool.execution_complete", d1, false),
            call("t2"),
        ];
        let copilot = "/h/.copilot/session-state/65f8cef9-7dd8-46fa-9f6a-78cc95f68ab3/events.jsonl";
        let found = calls_over("copilot", &[(copilot, events.concat())]);
        assert_eq!(
            found,
            ["events.jsonl unit 6: the child's call Some(\"t2\") after its own end"]
        );
    }

    /// reasonix registers its child on each of the child's hooks, so each call
    /// the child makes after its row's inferred end is found, though the hook
    /// that carries it brings the child back, or a unit of the root's comes
    /// between them. The first lands inside `B1_CASCADE_GRACE`, which waits
    /// only on the parent's next dispatch.
    #[test]
    fn the_calls_that_re_register_an_ended_child_are_found() {
        let hook = rx_hook;
        let child = RX_CHILD;
        let hooks = [
            hook(0, "s1", "SessionStart", ""),
            hook(1000, "s1", "PreToolUse", "explore"),
            hook(2000, child, "PreToolUse", "read_file"),
            hook(3000, "s1", "PostToolUse", "explore"),
            hook(3500, child, "PreToolUse", "read_file"),
            hook(4000, child, "PostToolUse", "read_file"),
            hook(4200, "s1", "PreToolUse", "read_file"),
            hook(4500, child, "PreToolUse", "read_file"),
        ];
        let found = calls_over("reasonix", &[(HOOK_PAYLOADS, hooks.concat())]);
        let call =
            |unit| format!("{HOOK_PAYLOADS} unit {unit}: the child's call None after its own end");
        assert_eq!(found, [call(5), call(8)]);
    }

    /// A reasonix hook line at `ms` in `session`, naming `tool`.
    fn rx_hook(ms: u64, session: &str, event: &str, tool: &str) -> String {
        let v = json!({"_pixtuoid_source": "reasonix", "event": event,
            "sessionId": session, "cwd": "/p", "toolName": tool, "toolArgs": {},
            FORWARDED_AT_STAMP: ms});
        format!("{v}\n")
    }

    /// The child the root `s1` of [`rx_hook`]'s runs.
    const RX_CHILD: &str = "s1:subagent:c1";

    /// A child hook that brings the child back after its row's inferred end
    /// with the return of a call it ran, or an ask of its user, keeps that
    /// end: beside the child's work, its start only registers the child. A
    /// skill run's return restates its call, so it is found too.
    #[test]
    fn a_childs_return_or_ask_keeps_its_end() {
        let call =
            |unit| format!("{HOOK_PAYLOADS} unit {unit}: the child's call None after its own end");
        for (event, tool, expected) in [
            ("PostToolUse", "read_file", vec![call(6)]),
            ("PostToolUse", "run_skill", vec![call(5), call(6)]),
            ("Notification", "", vec![call(6)]),
            ("PermissionRequest", "read_file", vec![call(6)]),
        ] {
            let hooks = [
                rx_hook(0, "s1", "SessionStart", ""),
                rx_hook(1000, "s1", "PreToolUse", "explore"),
                rx_hook(2000, RX_CHILD, "PreToolUse", tool),
                rx_hook(3000, "s1", "PostToolUse", "explore"),
                rx_hook(3500, RX_CHILD, event, tool),
                rx_hook(4000, RX_CHILD, "PreToolUse", "read_file"),
            ];
            let found = calls_over("reasonix", &[(HOOK_PAYLOADS, hooks.concat())]);
            assert_eq!(found, expected, "{event} {tool}");
        }
    }

    /// A codex child its own turn end ended calls on in its next turn, which
    /// its prompt's hook or its rollout's start of that turn brings it back
    /// for: neither carries the ended life's work. Brought back by neither,
    /// its call is found.
    #[test]
    fn a_codex_childs_next_turn_calls_on() {
        const ROOT: &str = "01a26dfd-afcf-7491-a20d-2a670777a198";
        const CHILD: &str = "01a26dfd-bc16-7742-be8c-d625b0d4436e";
        let hook = |ms: u64, event: &str, turn: &str, with: Value| {
            let mut v = json!({"_pixtuoid_source": "codex", "hook_event_name": event,
                "session_id": ROOT, "turn_id": turn, "cwd": "/p", "model": "gpt-5.5",
                FORWARDED_AT_STAMP: ms});
            (v.as_object_mut().expect("an object"))
                .extend(with.as_object().cloned().unwrap_or_default());
            format!("{v}\n")
        };
        let child = |ms, event, turn| hook(ms, event, turn, json!({"agent_id": CHILD}));
        let task = |ms, kind: &str, turn: &str| {
            let v = json!({"timestamp": iso(ms), "type": "event_msg",
                "payload": {"type": kind, "turn_id": turn}});
            format!("{v}\n")
        };
        let (first, next) = (
            "01a26dfd-bc3c-7381-a70d-97162f08120a",
            "01a26dfd-cc3c-7381-a70d-97162f08120b",
        );
        let rollout = format!("rollout-2026-12-12T22-01-15-{CHILD}.jsonl");
        for (by_hook, by_rollout, expected) in
            [(false, false, 1), (true, false, 0), (false, true, 0)]
        {
            let spawn = json!({"tool_name": "spawn_agent", "tool_input": {}, "tool_use_id": "c0"});
            let mut hooks = vec![
                hook(0, "SessionStart", "", json!({})),
                hook(100, "UserPromptSubmit", "", json!({})),
                hook(1000, "PreToolUse", "", spawn),
                hook(1050, "PostToolUse", "", json!({"tool_use_id": "c0"})),
                child(1100, "SubagentStart", ""),
                child(1200, "UserPromptSubmit", first),
            ];
            let meta = json!({"timestamp": iso(1100), "type": "session_meta",
                "payload": {"id": CHILD, "parent_thread_id": ROOT, "cwd": "/p"}});
            let mut ran = vec![
                format!("{meta}\n"),
                task(1100, "task_started", first),
                task(3000, "task_complete", first),
            ];
            if by_hook {
                hooks.push(child(4000, "UserPromptSubmit", next));
            }
            if by_rollout {
                ran.push(task(4000, "task_started", next));
            }
            hooks.push(hook(6000, "PreToolUse", next,
                json!({"agent_id": CHILD, "tool_name": "Bash", "tool_input": {}, "tool_use_id": "c1"})));
            let found = calls_over(
                "codex",
                &[
                    (HOOK_PAYLOADS, hooks.concat()),
                    (rollout.as_str(), ran.concat()),
                ],
            );
            assert_eq!(found.len(), expected, "{by_hook} {by_rollout}: {found:?}");
        }
    }

    /// A child's first end stands for its life: a later end in one file leaves
    /// the call another file stamps strictly after the earlier end found.
    #[test]
    fn a_child_call_after_the_earlier_of_two_ends_is_found() {
        let found = cc_found(
            vec![cc_notice(1000), cc_notice(2000)],
            vec![cc_child_call(2000)],
        );
        assert_eq!(found.len(), 1, "{found:?}");
    }

    /// An unstamped unit ahead of a file's first stamp sits at that stamp,
    /// whether or not the unit carrying it holds events: a notice ahead of a
    /// stamped eventless line at 1000 ends the child before a call another file
    /// stamps 2000, though the file's first event line after it is stamped 3000.
    #[test]
    fn an_unstamped_leading_end_sits_at_its_files_first_stamp() {
        let mut unstamped = cc_notice(0);
        unstamped
            .as_object_mut()
            .expect("an object")
            .remove("timestamp");
        let eventless = json!({"type": "system", "timestamp": iso(1000)});
        let mut later = cc_notice(3000);
        later["message"]["content"] = "<task-notification>\n<task-id>a9</task-id>\n\
            <status>completed</status>\n</task-notification>"
            .into();
        let found = cc_found(vec![unstamped, eventless, later], vec![cc_child_call(2000)]);
        assert_eq!(found.len(), 1, "{found:?}");
    }

    /// Two files' units order only by distinct stamps: a child's call that
    /// shares its end's stamp from another file is no evidence either way.
    #[test]
    fn a_child_call_stamped_with_its_end_in_another_file_is_no_finding() {
        let found = cc_found(vec![cc_notice(2000)], vec![cc_child_call(2000)]);
        assert!(found.is_empty(), "{found:?}");
    }

    #[test]
    fn a_child_started_again_calls_on() {
        let found = cc_found(
            vec![cc_notice(1000)],
            vec![cc_child_start(2000), cc_child_call(3000)],
        );
        assert!(found.is_empty(), "{found:?}");
    }

    /// A child that calls on once its walkout is done and its slot gone, as a
    /// child its CLI runs in the background does, is still found.
    #[test]
    fn a_call_after_the_childs_walkout_is_found() {
        let prompt = cc_hook("UserPromptSubmit", 3000, false, json!({"prompt": "go"}));
        let found = cc_found(vec![cc_notice(1000)], vec![prompt, cc_child_call(10_000)]);
        assert_eq!(
            found,
            [format!(
                "{HOOK_PAYLOADS} unit 3: the child's call Some(\"t1\") after its own end"
            )]
        );
    }

    /// A start that leaves the child ended, as its transcript's first sight
    /// does, keeps the end it found.
    #[test]
    fn a_start_that_leaves_the_child_ended_keeps_its_end() {
        let text = |units: &[Value]| units.iter().map(|u| format!("{u}\n")).collect();
        let row = json!({"type": "system", "timestamp": iso(2000), "sessionId": "s1"});
        let files = [
            ("s1.jsonl", text(&[cc_notice(1000)])),
            ("s1/subagents/agent-a1.jsonl", text(&[row])),
            (
                HOOK_PAYLOADS,
                text(&[cc_child_start(500), cc_child_call(2000)]),
            ),
        ];
        let found = calls_over("claude-code", &files);
        assert_eq!(
            found,
            [format!(
                "{HOOK_PAYLOADS} unit 2: the child's call Some(\"t1\") after its own end"
            )]
        );
    }

    /// The reducer drops every later call of a child its end reached before
    /// any slot did, so the office never shows that child's work.
    #[test]
    fn a_call_after_an_end_that_beat_the_childs_slot_is_found() {
        let text = |units: &[Value]| units.iter().map(|u| format!("{u}\n")).collect();
        let files = [
            ("s1.jsonl", text(&[cc_notice(1000)])),
            (HOOK_PAYLOADS, text(&[cc_child_call(2000)])),
        ];
        let found = calls_over("claude-code", &files);
        assert_eq!(
            found,
            [format!(
                "{HOOK_PAYLOADS} unit 1: the child's call Some(\"t1\") after its own end"
            )]
        );
    }
}
