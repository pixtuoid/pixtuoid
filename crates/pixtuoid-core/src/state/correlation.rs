//! The reducer's cross-slot correlation maps, extracted into one struct.
//! Don't move these maps onto `AgentSlot`: they span slots and are
//! deliberately not a semver surface.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use crate::AgentId;
use crate::source::{CopyId, DEFAULT_POLL_INTERVAL, Transport};
use crate::state::calls::CallLedger;
use crate::state::requests::ActionRequests;
use crate::state::turns::TurnLedger;

/// How long the trailing events of a life a hook ended, or of a child end of
/// its CLI's own ([`Correlation::ended_within_straggler_window`]), are refused
/// (#242, either transport), and how long a top-level life a hook ended
/// revives only on a hook start. Hook connections are per-connection
/// spawned tasks, so a session's SessionEnd and a trailing TurnEnd/ToolUseEnd can
/// be DELIVERED reordered, and the straggler's `Identity` would otherwise
/// re-register the ended session with NO SessionEnd left to remove it. The
/// window covers same-machine scheduling jitter while never visibly delaying a
/// genuine revival.
///
// `pub` + `#[doc(hidden)]`: these tuning knobs are visible only so this crate's
// integration tests derive their timing offsets from them; cargo-semver-checks skips a path docs hide:
// https://github.com/obi1kenobi/trustfall-rustdoc-adapter/blob/b24088502d1cc1fcdbdb5037407e3a90c4e33b18/src/rustdoc_schema.graphql#L1360-L1365
#[doc(hidden)]
pub const STRAGGLER_TTL: Duration = Duration::from_secs(5);

/// The slack a window sized past the watcher's polls adds to them.
const HALF_A_POLL: Duration = Duration::from_secs(DEFAULT_POLL_INTERVAL.as_secs() / 2);

/// How long a child's end refuses a re-registration of that child (#244), the
/// freshness [`Correlation::recent_child_end`] checks. Sized past the watcher's
/// poll backstop, the worst case for a late transcript first-sight, the dead
/// child's echo. Within it [`authorizes`](crate::state::reducer::Reducer::authorizes)
/// readmits only a new life under a live parent, and owns which attempts count
/// as one.
#[doc(hidden)]
pub const CHILD_END_GATE_TTL: Duration = DEFAULT_POLL_INTERVAL.saturating_add(HALF_A_POLL);

/// How long a child's [`Lifecycle`] is RETAINED after it ended — the
/// `parent_id` memory the #246 parentless-revival re-link reads.
///
/// Deliberately LONGER than [`CHILD_END_GATE_TTL`]: the GATE is bounded by
/// the watcher's poll backstop, while the MEMORY must span a TURN gap,
/// which is unbounded. Sharing one clock meant a child idle past
/// [`CHILD_END_GATE_TTL`] came back an ORPHAN, the exact phantom #246 exists
/// to eliminate. The gate is
/// unaffected: [`Correlation::recent_child_end`] applies its OWN
/// freshness check.
#[doc(hidden)]
pub const CHILD_END_RELINK_TTL: Duration = Duration::from_secs(300);

/// How long an [`AgentEvent::ProofOfLife`](crate::AgentEvent::ProofOfLife) vouch exempts its slot from the
/// staleness sweeps (#220). The probe is ground truth that the OWNING PROCESS
/// is alive, while every `stale_threshold` window only models event silence — so a
/// vouched slot must not be swept on silence alone: two missed polls plus
/// slack.
#[doc(hidden)]
pub const PROOF_OF_LIFE_TTL: Duration = DEFAULT_POLL_INTERVAL
    .saturating_mul(2)
    .saturating_add(HALF_A_POLL);

/// The ends and parent link that decide what may create or revive an id.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub(super) struct Lifecycle {
    /// The last APPLIED parent link.
    pub(super) parent_id: Option<AgentId>,
    /// The child's end; its slot's removal stamps one only when none came, and
    /// an end of its own replaces an inferred one.
    pub(super) child_end: Option<ChildEnd>,
    /// When a hook ended this top-level life.
    pub(super) hook_ended_at: Option<SystemTime>,
}

impl Lifecycle {
    /// A CHILD's record: linked under a parent, or seen ending as one.
    fn is_child(&self) -> bool {
        self.parent_id.is_some() || self.child_end.is_some()
    }
}

/// How a child's end was learned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ChildEnd {
    /// Its CLI's own SessionEnd for it.
    Reported(SystemTime),
    /// Its own turn's end
    /// ([`ChildEndInference::OwnTurnEnd`](crate::source::registry::ChildEndInference::OwnTurnEnd)),
    /// read from its own transcript.
    OwnTurn(SystemTime),
    /// Its slot was removed with no end of its own, after a cascade or a stale
    /// sweep: pixtuoid's guess.
    Inferred(SystemTime),
}

impl ChildEnd {
    fn at(self) -> SystemTime {
        match self {
            Self::Reported(at) | Self::OwnTurn(at) | Self::Inferred(at) => at,
        }
    }
}

/// The life a parent link lands on, for [`Correlation::link_applied_parent`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LinkedLife {
    /// It lives on, so the link revives its record.
    Live,
    /// Its slot walks out, and its end still times the straggler window and
    /// the child gate.
    Exiting,
}

/// Per agent, the wire ids already counted. Nested (not `(AgentId, String)`-keyed)
/// so a membership probe borrows `&str` without allocating and a life's eviction
/// is one `remove`.
#[derive(Debug, Default, Clone, PartialEq)]
pub(super) struct Counted(HashMap<AgentId, HashSet<String>>);

impl Counted {
    /// Whether what `id` names counts for `agent`: an id once, which this then
    /// holds, and no id every time.
    pub(super) fn first(&mut self, agent: AgentId, id: Option<&str>) -> bool {
        let Some(id) = id else {
            return true;
        };
        let ids = self.0.entry(agent).or_default();
        let new = !ids.contains(id);
        if new {
            ids.insert(id.to_string());
        }
        new
    }

    /// `agent`'s life ended, and its ids with it.
    pub(super) fn forget(&mut self, agent: &AgentId) {
        self.0.remove(agent);
    }

    /// How many ids it holds.
    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.0.values().map(HashSet::len).sum()
    }
}

/// A [`CopyId`] keyed by the source whose transcripts it is unique across.
type SourceCopy = (Arc<str>, CopyId);

/// How long a [`CopyId`] outlives the last agent holding it: the span a
/// [`Today`](crate::state::Today) counts, so a fork made within it of an ended
/// session counts none of what it copied.
#[doc(hidden)]
pub const COPY_RETENTION: Duration = Duration::from_hours(24);

/// The [`CopyId`]s a source's agents read, with who counts each and who holds
/// it: its first reader counts it, and a later one, its fork, reads it without
/// counting it. An id is kept while any reader lives and for
/// [`COPY_RETENTION`] after the last one's slot goes: a slot's end releases its
/// ids rather than dropping them.
#[derive(Debug, Default, Clone, PartialEq)]
pub(super) struct CopyHolders {
    ids: HashMap<SourceCopy, Readers>,
    held: HashMap<AgentId, HashSet<SourceCopy>>,
    /// Each id whose last live reader ended, oldest end first.
    expiry: VecDeque<(SystemTime, SourceCopy)>,
}

/// Who counts one [`CopyId`], and who holds it now.
#[derive(Debug, Clone, PartialEq)]
struct Readers {
    /// The one that counted it, whose re-read in any life is its own again.
    counter: AgentId,
    live: HashSet<AgentId>,
    /// When the last live reader went, while none has read it since.
    released: Option<SystemTime>,
}

impl CopyHolders {
    /// Whether `agent` may count what `id` names under `source`: no id, an id
    /// no agent holds or is kept for, or one `agent` counted, in this life or
    /// an earlier one. `agent` holds `id` either way.
    pub(super) fn claim(&mut self, source: &Arc<str>, agent: AgentId, id: Option<&CopyId>) -> bool {
        let Some(id) = id else {
            return true;
        };
        let key = (Arc::clone(source), id.clone());
        let readers = self.ids.entry(key.clone()).or_insert_with(|| Readers {
            counter: agent,
            live: HashSet::new(),
            released: None,
        });
        let counts = readers.counter == agent;
        readers.live.insert(agent);
        readers.released = None;
        self.held.entry(agent).or_default().insert(key);
        counts
    }

    /// `agent`'s slot went at `now`: an id it was the last live reader of is
    /// kept for [`COPY_RETENTION`].
    pub(super) fn release(&mut self, agent: AgentId, now: SystemTime) {
        for key in self.held.remove(&agent).into_iter().flatten() {
            let Some(readers) = self.ids.get_mut(&key) else {
                continue;
            };
            readers.live.remove(&agent);
            if readers.live.is_empty() {
                readers.released = Some(now);
                self.expiry.push_back((now, key));
            }
        }
    }

    /// Forget each id released [`COPY_RETENTION`] ago or more that no agent
    /// has read since.
    fn expire(&mut self, now: SystemTime) {
        while let Some((at, _)) = self.expiry.front()
            && elapsed_at_least(now, *at, COPY_RETENTION)
        {
            let Some((at, key)) = self.expiry.pop_front() else {
                break;
            };
            // A later read kept it, or a later end released it again.
            if self.ids.get(&key).is_some_and(|r| r.released == Some(at)) {
                self.ids.remove(&key);
            }
        }
    }

    /// How many ids it keeps, plus each agent's holds; `expiry` is not counted:
    /// by design it keeps each release [`COPY_RETENTION`], past any test's stream.
    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        let Self {
            ids,
            held,
            expiry: _,
        } = self;
        ids.len() + held.values().map(HashSet::len).sum::<usize>()
    }
}

/// The reducer-private correlation maps. In/out criterion for a future
/// map: PASSIVE cross-event memory (consulted to interpret a later event)
/// lives here; ARMED actions that mutate the scene on a schedule
/// (`pending_b1_cascades` and its fire pass) stay on `Reducer`.
#[derive(Debug, Default, Clone, PartialEq)]
pub(super) struct Correlation {
    /// One record per id, outliving its slot, read by
    /// [`Reducer::authorizes`](super::reducer::Reducer::authorizes).
    pub(super) lifecycles: HashMap<AgentId, Lifecycle>,
    /// Sweep-exemption timestamps from [`AgentEvent::ProofOfLife`](crate::AgentEvent::ProofOfLife) (#220):
    /// a slot vouched for within
    /// [`PROOF_OF_LIFE_TTL`] is skipped by `sweep_stale`'s candidate collection.
    pub(super) recent_proof_of_life: HashMap<AgentId, SystemTime>,
    pub(super) action_requests: ActionRequests,
    pub(super) turns: TurnLedger,
    pub(super) calls: CallLedger,
    /// Usage readings already counted into `tokens_used`, by the id a wire that
    /// repeats one gives it. Never swept, only forgotten with the slot: a
    /// rewritten transcript re-reads readings of any age.
    pub(super) counted_readings: Counted,
    /// The holders of the calls' [`CopyId`]s.
    pub(super) call_holders: CopyHolders,
    /// The holders of the readings' [`CopyId`]s.
    pub(super) reading_holders: CopyHolders,
    /// Agents whose transcript events are live work, per
    /// [`AgentEvent::Backlog`](crate::AgentEvent::Backlog). Absent is closed: a
    /// reader that fails to declare costs its agent the count, and never counts
    /// a replay. A marker is its read's: no end of a life clears it, and
    /// [`Reducer::tick`](super::reducer::Reducer::tick) drops one no slot holds.
    pub(super) caught_up: HashSet<AgentId>,
    /// Slots whose model an [`AgentEvent::ModelInfo`](crate::AgentEvent::ModelInfo)
    /// set, which no [`AgentEvent::ModelHint`](crate::AgentEvent::ModelHint)
    /// replaces.
    pub(super) model_set_by_info: HashSet<AgentId>,
    /// Each child an [`AgentEvent::ParentLink`](crate::AgentEvent::ParentLink)
    /// named, with that parent: the one whose
    /// [`AgentEvent::Dispatched`](crate::AgentEvent::Dispatched) call's end
    /// then doesn't end it, and the one its registration links under. Kept by
    /// id, since that word can land before the child's first hook.
    pub(super) parent_links: HashMap<AgentId, AgentId>,
    /// Each open call an [`AgentEvent::Dispatched`](crate::AgentEvent::Dispatched)
    /// named, by its agent and id, with the child it runs: that call's end
    /// ends the child. Kept by id, since the call's start, and its end, can
    /// land before the child's registration and the word itself.
    pub(super) dispatched: HashMap<(AgentId, Arc<str>), AgentId>,
    last_gc_at: Option<SystemTime>,
    /// When [`Correlation::gc`] last found that the machine had slept, the process
    /// had been stopped or the clock had been set: no agent's silence and no child
    /// end's age counts from before it.
    woke_at: Option<SystemTime>,
}

#[cfg(test)]
impl Correlation {
    /// Each map's name and size, read off an exhaustive destructure: a map
    /// added to the struct fails to compile here until it is measured.
    pub(super) fn sizes(&self) -> [(&'static str, usize); 12] {
        let Self {
            lifecycles,
            recent_proof_of_life,
            action_requests,
            turns,
            calls,
            counted_readings,
            call_holders,
            reading_holders,
            caught_up,
            model_set_by_info,
            parent_links,
            dispatched,
            last_gc_at: _,
            woke_at: _,
        } = self;
        [
            ("lifecycles", lifecycles.len()),
            ("recent_proof_of_life", recent_proof_of_life.len()),
            ("action_requests", action_requests.len()),
            ("turns", turns.len()),
            ("calls", calls.len()),
            ("counted_readings", counted_readings.len()),
            ("call_holders", call_holders.len()),
            ("reading_holders", reading_holders.len()),
            ("caught_up", caught_up.len()),
            ("model_set_by_info", model_set_by_info.len()),
            ("parent_links", parent_links.len()),
            ("dispatched", dispatched.len()),
        ]
    }
}

/// Freshness under a TTL, clock-regression-safe: `duration_since` returns
/// `Err` when `ts` is in the future, which folds to NOT-fresh. The ONE
/// spelling of the `elapsed < ttl` policy every correlation map and predicate
/// routes through, so the strict-`<` boundary can't drift across the sites.
pub(super) fn is_fresh(now: SystemTime, ts: SystemTime, ttl: Duration) -> bool {
    now.duration_since(ts).is_ok_and(|d| d < ttl)
}

/// Where the awake time since `at` counts from: `woke_at`, the last wake, if it
/// came later, as nothing is read asleep.
fn awake_since(woke_at: Option<SystemTime>, at: SystemTime) -> SystemTime {
    woke_at.map_or(at, |woke| woke.max(at))
}

/// Whether `ttl` has ELAPSED since `ts` — the `>=` (inclusive) complement of
/// [`is_fresh`], clock-regression-safe (a backward clock reads as NOT-yet-
/// elapsed rather than panicking like a hand-rolled `duration_since().unwrap()`
/// would). See [`elapsed_past`] for the strict `>` variant: the boundary case
/// differs and is separately test-pinned, so the two stay distinct.
pub(super) fn elapsed_at_least(now: SystemTime, ts: SystemTime, ttl: Duration) -> bool {
    now.duration_since(ts).is_ok_and(|d| d >= ttl)
}

/// [`elapsed_at_least`] with a STRICT `>`. The exit-grace GC's boundary rides
/// this.
pub(super) fn elapsed_past(now: SystemTime, ts: SystemTime, ttl: Duration) -> bool {
    now.duration_since(ts).is_ok_and(|d| d > ttl)
}

impl Correlation {
    /// Whether a child end of `id` landed after `since`, however old.
    pub(super) fn child_ended_since(&self, id: AgentId, since: SystemTime) -> bool {
        self.lifecycles
            .get(&id)
            .and_then(|l| l.child_end)
            .is_some_and(|end| end.at() > since)
    }

    /// Whether `id`'s last child end is its own turn's.
    pub(super) fn last_end_was_own_turn(&self, id: AgentId) -> bool {
        self.lifecycles
            .get(&id)
            .is_some_and(|l| matches!(l.child_end, Some(ChildEnd::OwnTurn(_))))
    }

    /// Whether `id`'s child end is at least `age` old.
    pub(super) fn child_ended_before(&self, id: AgentId, now: SystemTime, age: Duration) -> bool {
        self.lifecycles
            .get(&id)
            .and_then(|l| l.child_end)
            .is_some_and(|end| elapsed_at_least(now, end.at(), age))
    }

    /// Whether `id` ended within [`STRAGGLER_TTL`] by a hook or by a child end
    /// of its CLI's own: a reordered trailing event of that life is a
    /// straggler.
    pub(super) fn ended_within_straggler_window(&self, id: AgentId, now: SystemTime) -> bool {
        self.lifecycles.get(&id).is_some_and(|l| {
            let own = match l.child_end {
                Some(ChildEnd::Reported(at) | ChildEnd::OwnTurn(at)) => Some(at),
                Some(ChildEnd::Inferred(_)) | None => None,
            };
            [l.hook_ended_at, own]
                .into_iter()
                .flatten()
                .any(|ts| is_fresh(now, ts, STRAGGLER_TTL))
        })
    }

    /// Whether only a hook start may revive `id`: a hook ended its top-level
    /// life within [`STRAGGLER_TTL`], and the CLI's hooks carry a start for any
    /// new one.
    pub(super) fn hook_owns_revival(&self, id: AgentId, now: SystemTime) -> bool {
        self.lifecycles.get(&id).is_some_and(|l| {
            l.hook_ended_at
                .is_some_and(|ts| is_fresh(now, ts, STRAGGLER_TTL))
        })
    }

    /// `id`'s end as a child within [`CHILD_END_GATE_TTL`] — the #244 gate's
    /// predicate.
    pub(super) fn recent_child_end(&self, id: AgentId, now: SystemTime) -> Option<ChildEnd> {
        self.lifecycles
            .get(&id)
            .and_then(|l| l.child_end)
            .filter(|end| is_fresh(now, awake_since(self.woke_at, end.at()), CHILD_END_GATE_TTL))
    }

    /// The parent `id` was last linked under, for a parentless new life to
    /// re-join (#246).
    pub(super) fn remembered_parent(&self, id: AgentId) -> Option<AgentId> {
        self.lifecycles.get(&id).and_then(|l| l.parent_id)
    }

    /// Record an APPLIED child→parent link, REVIVING a [`LinkedLife::Live`]
    /// record: clearing `child_end` marks it alive so [`Correlation::gc`] can't
    /// prune the memory while the child still lives. The ONE home of that
    /// coupled write — every arm that links calls it, so a new link site can't
    /// set `parent_id` and forget the clear.
    pub(super) fn link_applied_parent(
        &mut self,
        child: AgentId,
        parent: AgentId,
        life: LinkedLife,
    ) {
        let l = self.lifecycles.entry(child).or_default();
        l.parent_id = Some(parent);
        if life == LinkedLife::Live {
            l.child_end = None;
        }
    }

    /// A session ended: a child's end from either transport, else a hook's end
    /// of a top-level life. Stamped whether or not its slot exists, which
    /// covers the Stop-before-Start reorder (#242/#244). A child's end never
    /// stamps the hook clock: its next turn may be announced by its transcript
    /// alone (Codex, #246), which that clock would refuse.
    /// A child the record already knows ends by its own word even when its
    /// decoder can't tell `as_child` (opencode's `session.deleted`).
    pub(super) fn note_end(&mut self, id: AgentId, by: Transport, as_child: bool, now: SystemTime) {
        let known_child = self.lifecycles.get(&id).is_some_and(Lifecycle::is_child);
        if as_child || known_child {
            self.lifecycles.entry(id).or_default().child_end = Some(ChildEnd::Reported(now));
        } else if by == Transport::Hook {
            self.lifecycles.entry(id).or_default().hook_ended_at = Some(now);
        }
    }

    /// The child `id` ended with its own turn ([`ChildEnd::OwnTurn`]).
    pub(super) fn note_own_turn_end(&mut self, id: AgentId, now: SystemTime) {
        self.lifecycles.entry(id).or_default().child_end = Some(ChildEnd::OwnTurn(now));
    }

    /// `id`'s slot was removed: a child with no end of its own ends here,
    /// inferred, arming #244-w2 (`get_or_insert` keeps an earlier stamp).
    pub(super) fn note_removed(&mut self, id: AgentId, now: SystemTime) {
        if let Some(l) = self.lifecycles.get_mut(&id)
            && l.is_child()
        {
            l.child_end.get_or_insert(ChildEnd::Inferred(now));
        }
    }

    /// Prune the correlation maps a clock bounds.
    ///
    /// A [`Lifecycle`] lives while any clock it carries does: a linked live
    /// child's memory, a child end under [`CHILD_END_RELINK_TTL`] (not the
    /// gate's TTL), or a hook end under [`STRAGGLER_TTL`].
    pub(super) fn gc(&mut self, now: SystemTime) {
        // The machine slept, the process was stopped or the clock was set. Judged
        // on `now`, since the reducer reads no clock of its own: `Instant::now`
        // panics on wasm32.
        if self
            .last_gc_at
            .replace(now)
            .is_some_and(|last| !is_fresh(now, last, DEFAULT_POLL_INTERVAL))
        {
            self.woke_at = Some(now);
        }
        self.recent_proof_of_life
            .retain(|_, ts| is_fresh(now, *ts, PROOF_OF_LIFE_TTL));
        self.call_holders.expire(now);
        self.reading_holders.expire(now);
        self.lifecycles.retain(|_, l| {
            let child = match l.child_end {
                None => l.parent_id.is_some(),
                Some(end) => is_fresh(
                    now,
                    awake_since(self.woke_at, end.at()),
                    CHILD_END_RELINK_TTL,
                ),
            };
            child
                || l.hook_ended_at
                    .is_some_and(|ts| is_fresh(now, ts, STRAGGLER_TTL))
        });
    }

    /// How long an agent last heard at `heard_at` has been silent awake.
    pub(super) fn silence(&self, heard_at: SystemTime, now: SystemTime) -> Duration {
        now.duration_since(awake_since(self.woke_at, heard_at))
            .unwrap_or(Duration::ZERO)
    }

    /// Whether `id` holds a FRESH probe vouch. The single freshness predicate
    /// shared by `sweep_stale`'s own-id exemption and its delegating-ancestor
    /// walk, so the TTL logic can't fork.
    pub(super) fn vouch_fresh(&self, id: &AgentId, now: SystemTime) -> bool {
        self.recent_proof_of_life
            .get(id)
            .is_some_and(|t| is_fresh(now, *t, PROOF_OF_LIFE_TTL))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elapsed_helpers_pin_inclusive_vs_strict_and_survive_a_backward_clock() {
        let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1000);
        let ttl = Duration::from_millis(1500);
        // Exactly AT the boundary: `>=` fires, strict `>` does NOT — the
        // load-bearing distinction (exit-grace GC uses `>`, grace timers `>=`).
        let at = t0 + ttl;
        assert!(elapsed_at_least(at, t0, ttl), ">= fires at the boundary");
        assert!(
            !elapsed_past(at, t0, ttl),
            "> does NOT fire at the boundary"
        );
        let past = t0 + ttl + Duration::from_millis(1);
        assert!(elapsed_at_least(past, t0, ttl) && elapsed_past(past, t0, ttl));
        let before = t0 + Duration::from_millis(1499);
        assert!(!elapsed_at_least(before, t0, ttl) && !elapsed_past(before, t0, ttl));
        let backward = t0 - Duration::from_secs(10);
        assert!(!elapsed_at_least(backward, t0, ttl) && !elapsed_past(backward, t0, ttl));
    }

    /// A fixed anchor well past the epoch so `t0 + TTL` never under/overflows.
    fn t0() -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000)
    }

    #[test]
    fn straggler_window_expires_at_exactly_its_ttl() {
        let id = AgentId::from_parts("claude-code", "s1");
        let mut corr = Correlation::default();
        corr.note_end(id, Transport::Hook, false, t0());
        let just_inside = t0() + STRAGGLER_TTL - Duration::from_millis(1);
        assert!(corr.hook_owns_revival(id, just_inside));
        assert!(corr.ended_within_straggler_window(id, just_inside));
        assert!(
            !corr.hook_owns_revival(id, t0() + STRAGGLER_TTL),
            "freshness is strict: elapsed == TTL is expired"
        );
        assert!(
            corr.recent_child_end(id, just_inside).is_none(),
            "a hook end of a never-child is not a child end"
        );
    }

    #[test]
    fn child_end_gate_expires_at_exactly_its_ttl() {
        let id = AgentId::from_parts("claude-code", "child");
        let mut corr = Correlation::default();
        corr.note_end(id, Transport::Hook, true, t0());
        let just_inside = t0() + CHILD_END_GATE_TTL - Duration::from_millis(1);
        assert!(corr.recent_child_end(id, just_inside).is_some());
        assert!(
            corr.recent_child_end(id, t0() + CHILD_END_GATE_TTL)
                .is_none(),
            "freshness is strict: elapsed == TTL is expired"
        );
    }

    #[test]
    fn link_applied_parent_revives_only_a_live_life() {
        let [child, walking, parent] =
            ["child", "walking", "parent"].map(|s| AgentId::from_parts("claude-code", s));
        let mut corr = Correlation::default();
        corr.note_end(child, Transport::Hook, true, t0());
        corr.link_applied_parent(child, parent, LinkedLife::Live);
        let entry = &corr.lifecycles[&child];
        assert_eq!(entry.parent_id, Some(parent));
        assert_eq!(entry.child_end, None, "a live re-link clears the end");
        assert!(
            corr.recent_child_end(child, t0() + Duration::from_secs(1))
                .is_none(),
            "a revived entry is no longer 'recently ended'"
        );

        corr.note_end(walking, Transport::Hook, true, t0());
        corr.link_applied_parent(walking, parent, LinkedLife::Exiting);
        let entry = &corr.lifecycles[&walking];
        assert_eq!(entry.parent_id, Some(parent));
        assert_eq!(
            entry.child_end,
            Some(ChildEnd::Reported(t0())),
            "an exiting link kept no end"
        );
    }

    #[test]
    fn vouch_freshness_expires_at_exactly_its_ttl() {
        let id = AgentId::from_parts("claude-code", "s1");
        let mut corr = Correlation::default();
        corr.recent_proof_of_life.insert(id, t0());
        let just_inside = t0() + PROOF_OF_LIFE_TTL - Duration::from_millis(1);
        assert!(corr.vouch_fresh(&id, just_inside));
        assert!(
            !corr.vouch_fresh(&id, t0() + PROOF_OF_LIFE_TTL),
            "freshness is strict: elapsed == TTL is expired"
        );
    }

    #[test]
    fn silence_runs_only_across_a_gc_gap_under_a_poll() {
        let step = Duration::from_millis(1);
        let heard_at = t0() - DEFAULT_POLL_INTERVAL;
        for (now, silence) in [
            (
                t0() + DEFAULT_POLL_INTERVAL - step,
                DEFAULT_POLL_INTERVAL * 2 - step,
            ),
            (t0() + DEFAULT_POLL_INTERVAL, Duration::ZERO),
            (t0() - step, Duration::ZERO),
        ] {
            let mut corr = Correlation::default();
            corr.gc(t0());
            corr.gc(now);
            assert_eq!(corr.silence(heard_at, now), silence);
            let since = now + step;
            assert_eq!(corr.silence(since, since + step), step, "heard since");
        }
    }

    #[test]
    fn gc_prunes_each_map_at_exactly_its_ttl() {
        let old = AgentId::from_parts("claude-code", "old");
        let young = AgentId::from_parts("claude-code", "young");
        let step = Duration::from_millis(1);
        let mut corr = Correlation::default();
        corr.note_end(old, Transport::Hook, false, t0());
        corr.note_end(young, Transport::Hook, false, t0() + step);
        corr.gc(t0() + STRAGGLER_TTL);
        assert!(!corr.lifecycles.contains_key(&old));
        assert!(corr.lifecycles.contains_key(&young));

        let mut corr = Correlation::default();
        corr.recent_proof_of_life.insert(old, t0());
        corr.recent_proof_of_life.insert(young, t0() + step);
        corr.gc(t0() + PROOF_OF_LIFE_TTL);
        assert!(!corr.recent_proof_of_life.contains_key(&old));
        assert!(corr.recent_proof_of_life.contains_key(&young));

        let mut corr = Correlation::default();
        corr.note_end(old, Transport::Jsonl, true, t0());
        corr.note_end(young, Transport::Jsonl, true, t0() + step);
        let alive = AgentId::from_parts("claude-code", "alive");
        corr.link_applied_parent(
            alive,
            AgentId::from_parts("claude-code", "parent"),
            LinkedLife::Live,
        );
        corr.gc(t0() + CHILD_END_RELINK_TTL);
        assert!(!corr.lifecycles.contains_key(&old));
        assert!(corr.lifecycles.contains_key(&young));
        assert!(
            corr.lifecycles.contains_key(&alive),
            "a linked live child keeps its memory"
        );

        let mut corr = Correlation::default();
        let source: Arc<str> = Arc::from("claude-code");
        let (c1, c2) = (CopyId::new("c1"), CopyId::new("c2"));
        assert!(corr.reading_holders.claim(&source, old, Some(&c1)));
        assert!(corr.reading_holders.claim(&source, young, Some(&c2)));
        corr.reading_holders.release(old, t0());
        corr.reading_holders.release(young, t0() + step);
        corr.gc(t0() + COPY_RETENTION);
        assert_eq!(
            corr.reading_holders.len(),
            1,
            "only the older release lapsed"
        );
    }

    #[test]
    fn an_id_counts_once_per_agent() {
        let (a, b) = (
            AgentId::from_parts("claude-code", "a"),
            AgentId::from_parts("claude-code", "b"),
        );
        let mut counted = Counted::default();
        assert!(counted.first(a, Some("m")));
        assert!(!counted.first(a, Some("m")));
        assert!(counted.first(b, Some("m")), "another agent's");
    }

    #[test]
    fn a_copy_id_counts_for_its_first_reader_across_a_sources_agents() {
        let (a, b) = (
            AgentId::from_parts("claude-code", "a"),
            AgentId::from_parts("claude-code", "b"),
        );
        let (cc, omp): (Arc<str>, Arc<str>) = (Arc::from("claude-code"), Arc::from("omp"));
        let c = CopyId::new("c");
        let mut holders = CopyHolders::default();
        assert!(holders.claim(&cc, a, Some(&c)));
        assert!(holders.claim(&cc, a, Some(&c)), "its first reader's again");
        assert!(!holders.claim(&cc, b, Some(&c)), "a copy");
        assert!(holders.claim(&omp, b, Some(&c)), "another source's");
        assert!(holders.claim(&cc, b, None), "no id");
    }

    /// A fork of a fork: the first fork still holds what it copied after the
    /// parent ends, past any retention.
    #[test]
    fn a_live_holder_keeps_an_id_after_its_first_reader_ends() {
        let [p, f, g] = ["p", "f", "g"].map(|s| AgentId::from_parts("omp", s));
        let omp: Arc<str> = Arc::from("omp");
        let c = CopyId::new("c");
        let mut holders = CopyHolders::default();
        holders.claim(&omp, p, Some(&c));
        assert!(!holders.claim(&omp, f, Some(&c)));
        holders.release(p, t0());
        holders.expire(t0() + COPY_RETENTION);
        assert!(!holders.claim(&omp, g, Some(&c)));
    }

    #[test]
    fn a_released_id_is_kept_for_the_retention_then_forgotten() {
        let [a, b, c] = ["a", "b", "c"].map(|s| AgentId::from_parts("omp", s));
        let omp: Arc<str> = Arc::from("omp");
        let id = CopyId::new("id");
        let mut holders = CopyHolders::default();
        holders.claim(&omp, a, Some(&id));
        holders.release(a, t0());
        holders.expire(t0() + COPY_RETENTION / 2);
        assert!(!holders.claim(&omp, b, Some(&id)), "kept");
        holders.release(b, t0() + COPY_RETENTION / 2);
        holders.expire(t0() + COPY_RETENTION * 2);
        assert!(holders.claim(&omp, c, Some(&id)), "forgotten");
    }

    /// [`sweep_through`](crate::harness::sweep_through) for the maps alone.
    fn gc_through(corr: &mut Correlation, from: SystemTime, to: SystemTime) {
        let mut at = from;
        while at < to {
            at = to.min(at + DEFAULT_POLL_INTERVAL / 2);
            corr.gc(at);
        }
    }

    #[test]
    fn the_parent_link_outlives_the_end_gate_that_stops_gating() {
        let child = AgentId::from_parts("claude-code", "child");
        let parent = AgentId::from_parts("claude-code", "parent");
        let mut corr = Correlation::default();
        corr.link_applied_parent(child, parent, LinkedLife::Live);
        corr.note_end(child, Transport::Hook, true, t0());

        let after_gate = t0() + CHILD_END_GATE_TTL + Duration::from_secs(1);
        gc_through(&mut corr, t0(), after_gate);
        assert!(
            corr.recent_child_end(child, after_gate).is_none(),
            "the end gate must have lapsed"
        );
        assert_eq!(
            corr.remembered_parent(child),
            Some(parent),
            "the re-link memory must survive the gate it does not share a purpose with"
        );

        gc_through(&mut corr, after_gate, t0() + CHILD_END_RELINK_TTL);
        assert!(
            !corr.lifecycles.contains_key(&child),
            "the relink memory must still expire at its own budget"
        );
    }

    #[test]
    fn a_removal_stamps_only_a_child() {
        let root = AgentId::from_parts("claude-code", "root");
        let child = AgentId::from_parts("claude-code", "child");
        let mut corr = Correlation::default();
        corr.note_end(root, Transport::Hook, false, t0());
        corr.link_applied_parent(child, root, LinkedLife::Live);
        let removed = t0() + Duration::from_secs(4);
        corr.note_removed(root, removed);
        corr.note_removed(child, removed);
        assert!(
            corr.recent_child_end(root, removed).is_none(),
            "a root's removal is no child end"
        );
        assert!(
            corr.recent_child_end(child, removed).is_some(),
            "a child's removal is its end"
        );
    }
}
