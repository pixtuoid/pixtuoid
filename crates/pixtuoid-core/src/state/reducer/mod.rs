use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use crate::AgentId;
use crate::source::decoder::label_prefix_for;
use crate::source::registry::{ChildEndInference, SourceCaps};
use crate::source::{AgentEvent, Asker, CopyId, Resolution, ToolDetail, Transport};
use crate::state::calls::{Fact, Observed};
use crate::state::correlation::{Correlation, LinkedLife, elapsed_at_least};
use crate::state::fsm::SettleCtx;
use crate::state::requests::{Raise, Seen};
use crate::state::turns::{Brackets, End, Start};
use crate::state::{
    ActivityState, AgentSlot, SceneState, Today, ToolKind, ToolUse, TurnKey, fsm, scope,
};

#[doc(hidden)]
pub use crate::state::correlation::{
    CHILD_END_GATE_TTL, CHILD_END_RELINK_TTL, COPY_RETENTION, PROOF_OF_LIFE_TTL, STRAGGLER_TTL,
};

/// How long to keep an exiting agent's slot alive after `SessionEnd` so the
/// walkout-to-door animation has time to play before the slot is removed.
pub const EXIT_GRACE_WINDOW: Duration = Duration::from_millis(4500);

// A hook end's clock runs from the end, so it must outlast the walkout it
// spans, or an exiting slot's end would expire before its slot does.
const _: () = assert!(EXIT_GRACE_WINDOW.as_nanos() < STRAGGLER_TTL.as_nanos());

/// Defers a drained parent's b1 cascade (#151): one FSEvents coalescing hop,
/// deliberately NOT the `DEFAULT_POLL_INTERVAL` backstop.
#[doc(hidden)]
pub const B1_CASCADE_GRACE: Duration = Duration::from_millis(2500);

/// Silence mid-tool past this reads as death. It outlasts the ten minutes Claude
/// Code lets a foreground command ask for by default
/// (<https://code.claude.com/docs/en/tools-reference#timeout-and-output-limits>).
#[doc(hidden)]
pub const STALE_TOOL_TIMEOUT: Duration = Duration::from_secs(15 * 60);
/// Never reaps a human on a break.
#[doc(hidden)]
pub const STALE_IDLE_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// For a prompt that waits for its person, and a hook-silent delegation.
#[doc(hidden)]
pub const STALE_BLOCKED_TIMEOUT: Duration = Duration::from_secs(60 * 60);
/// A slot that never named its cwd is a seeding ghost.
#[doc(hidden)]
pub const STALE_UNKNOWN_CWD_TIMEOUT: Duration = Duration::from_secs(3 * 60);

/// [`STALE_IDLE_TIMEOUT`] for a source whose [`SourceCaps::short_idle_reap`]
/// holds: a human on a break comes back with their next turn.
#[doc(hidden)]
pub const STALE_SHORT_IDLE_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// `slot`'s source's caps; `None` for an unregistered source.
fn caps_of(slot: &AgentSlot) -> Option<SourceCaps> {
    crate::source::registry::descriptor_for(&slot.source).map(|d| d.caps())
}

/// Whether `slot`'s source brackets its turns ([`SourceCaps::brackets_turns`]).
fn brackets_turns(slot: &AgentSlot) -> bool {
    caps_of(slot).is_some_and(|c| c.brackets_turns)
}

/// Which Task end arms b1 for `slot`; an unregistered source keeps the drain.
fn child_end_inference(slot: &AgentSlot) -> ChildEndInference {
    caps_of(slot).map_or(ChildEndInference::TaskDrain, |c| c.child_end_inference)
}

/// Whether `slot` is a child its own turn end ends
/// ([`ChildEndInference::OwnTurnEnd`]).
fn ends_with_own_turn(slot: &AgentSlot) -> bool {
    slot.parent_id.is_some() && child_end_inference(slot) == ChildEndInference::OwnTurnEnd
}

fn shows_untracked_task(slot: &AgentSlot) -> bool {
    matches!(
        slot.state,
        ActivityState::Running {
            item: Some(ToolUse {
                kind: ToolKind::Task,
                tool_use_id: None,
                ..
            })
        }
    )
}

fn starts_untracked_task(event: &AgentEvent) -> Option<AgentId> {
    match event {
        AgentEvent::ToolUseStart {
            agent_id,
            tool_use_id: None,
            detail: Some(d),
            ..
        } if d.is_task() => Some(*agent_id),
        _ => None,
    }
}

fn stale_threshold(slot: &AgentSlot) -> Duration {
    stale_threshold_with_caps(slot, caps_of(slot))
}

/// Policy half of [`stale_threshold`], split from the registry lookup so caps
/// combinations no registered source has YET are unit-testable with a synthetic
/// [`SourceCaps`].
fn stale_threshold_with_caps(
    slot: &AgentSlot,
    caps: Option<crate::source::registry::SourceCaps>,
) -> Duration {
    if slot.unknown_cwd {
        return STALE_UNKNOWN_CWD_TIMEOUT;
    }
    match &slot.state {
        // A Delegating slot on a source whose delegations are hook-silent
        // (in-process subagents that fire no hooks) emits NOTHING until the
        // dispatch tool's PostToolUse — `last_event_at` freezes for the whole
        // delegation, so a long run would be swept mid-turn on
        // `STALE_TOOL_TIMEOUT`. Keyed on the typed `ToolKind::Task`, never the display string:
        // a Generic tool spelling "Delegating" is not a delegation.
        ActivityState::Running {
            item:
                Some(ToolUse {
                    kind: ToolKind::Task,
                    ..
                }),
        } if caps.is_some_and(|c| c.delegations_are_hook_silent) => STALE_BLOCKED_TIMEOUT,
        ActivityState::Running {
            item: Some(ToolUse { .. }),
        } => STALE_TOOL_TIMEOUT,
        // The model's silence mid-turn may last as long as a tool's, and a
        // turn whose end was lost may hide a human on a break.
        ActivityState::Running { item: None } => STALE_TOOL_TIMEOUT.max(idle_threshold(caps)),
        ActivityState::Idle => idle_threshold(caps),
        ActivityState::RequiresAction { .. } => STALE_BLOCKED_TIMEOUT,
    }
}

fn idle_threshold(caps: Option<crate::source::registry::SourceCaps>) -> Duration {
    if caps.is_some_and(|c| c.short_idle_reap()) {
        STALE_SHORT_IDLE_TIMEOUT
    } else {
        STALE_IDLE_TIMEOUT
    }
}

/// Exactly the registry prefix (a `LabelDeriver`'s empty-cwd fallback) is a
/// [`LabelProvenance::PrefixFallback`](crate::state::LabelProvenance::PrefixFallback) the back-fill may still upgrade;
/// anything else is a real display name. Judged at the mint, not at back-fill
/// time — a bare-prefix Rename always lands on a slot whose source is already
/// set, so the slot's prefix is the right yardstick.
fn classify_rename(label: &str, source: &str) -> crate::state::SlotLabel {
    let prefix = label_prefix_for(source);
    if !prefix.is_empty() && label == prefix {
        crate::state::SlotLabel::prefix_fallback(label)
    } else {
        crate::state::SlotLabel::renamed(label)
    }
}

/// The two RAW wire strings a `ModelInfo` carries, bundled so the two
/// `Option<&str>`s (positionally interchangeable) can't be silently swapped at
/// the call site — the same hazard [`IdentityCtx`] exists to prevent.
#[derive(Clone, Copy)]
struct ModelObservation<'a> {
    model: Option<&'a str>,
    effort: Option<&'a str>,
}

/// Borrowed identity context threaded into slot registration, bundled
/// so the two `&str`s (`source`/`session_id`, positionally interchangeable)
/// can't be silently swapped at a call site.
#[derive(Clone, Copy)]
struct IdentityCtx<'a> {
    source: &'a str,
    session_id: &'a str,
    cwd: &'a std::path::Path,
}

/// First-wins cwd back-fill (#221): heal a MISSING cwd, never overwrite an
/// established one. Returns the healed cwd's basename when THIS call healed it;
/// only the SessionStart arm upgrades a fallback label from it, since
/// `Identity` carries no label authority.
fn backfill_cwd<'a>(slot: &mut AgentSlot, cwd: &'a std::path::Path) -> Option<&'a str> {
    if (slot.unknown_cwd || slot.cwd.as_os_str().is_empty())
        && let Some(base) = cwd
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|s| !s.is_empty())
    {
        slot.cwd = Arc::<std::path::Path>::from(cwd);
        slot.unknown_cwd = false;
        return Some(base);
    }
    None
}

/// Link an existing `slot` under the `parent` [`Reducer::resolve_parent_link`]
/// returned, recording the link: the one write every arm that links a slot
/// late applies.
fn link_existing(corr: &mut Correlation, slot: &mut AgentSlot, parent: AgentId) {
    slot.parent_id = Some(parent);
    let life = if slot.exiting_at.is_some() {
        LinkedLife::Exiting
    } else {
        LinkedLife::Live
    };
    corr.link_applied_parent(slot.agent_id, parent, life);
}

/// What a creating or reviving event asks of an id, for [`Reducer::authorizes`].
#[derive(Clone, Copy, PartialEq, Eq)]
struct Attempt {
    kind: AttemptKind,
    /// The one parent both the decision and the link read: the event's own,
    /// else the one the id was last linked under, a known child's next life
    /// (#246), else the one a background dispatch named it under before it
    /// registered.
    parent: Option<AgentId>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AttemptKind {
    /// A `SessionStart`.
    Start,
    /// A hook `Identity` (#221), which names no parent.
    Identity,
    /// A transcript `TurnStart` that opens a turn of a walking-out child its
    /// own turn end ends ([`ChildEndInference::OwnTurnEnd`]); asked only of
    /// that child's slot, since a turn's start registers none.
    NextTurn,
}

/// What [`Reducer::authorizes`] lets an attempt do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Verdict {
    /// Create under the attempt's parent.
    Create,
    /// Fold into the id's slot, and resurrect it in place when `revive`.
    Enrich { revive: bool },
    /// Neither: the id has no slot and may not get one.
    Refuse(Refusal),
}

/// Why [`Reducer::authorizes`] refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Refusal {
    /// An event of a life that ended within the straggler window (#242).
    Straggler,
    /// A re-registration of a child that already ended (#244).
    ChildEnded,
    /// A transcript sight of a top-level life a hook ended.
    HookOwnsRevival,
}

impl Refusal {
    fn log_start(self, agent_id: AgentId, ctx: IdentityCtx, proposed_parent: Option<AgentId>) {
        let session_id = ctx.session_id;
        match self {
            Self::Straggler => tracing::warn!(
                ?agent_id,
                ?session_id,
                ?proposed_parent,
                "skipped child SessionStart — its SessionEnd already passed \
                 (a late or reordered start, #242)"
            ),
            Self::ChildEnded => tracing::warn!(
                ?agent_id,
                ?session_id,
                ?proposed_parent,
                "skipped child SessionStart — the child already ended (#244)"
            ),
            Self::HookOwnsRevival => tracing::debug!(
                ?agent_id,
                ?session_id,
                "skipped a transcript's first sight — a hook ended this session"
            ),
        }
    }
}

/// Verdict of [`Reducer::preprocess`]. `#[must_use]` because every `Drop` arm
/// exists to STOP the event reaching the dispatch match — silently ignoring one
/// re-opens the leak the pre-pass was added to close.
#[must_use]
enum Preprocessed {
    /// An unnamed child's hook activity, or a call's fact for an id no slot
    /// holds.
    Drop,
    /// Survived the pre-pass, with what its call's record made of it, for a
    /// fact naming a call, and whether delegation applied it.
    Dispatch {
        observed: Option<Observed>,
        delegated: bool,
    },
}

/// A `ToolUseStart` as the `ToolUseStart` arm applies it: its wire fields, and
/// what its call's record made of it, `None` for a start naming no call.
#[derive(Clone, Copy)]
struct StartSeen<'a> {
    ids: WireIds<'a>,
    detail: Option<&'a ToolDetail>,
    observed: Option<Observed>,
}

/// The event coordinator: folds `AgentEvent`s into `SceneState`, owning the
/// cross-slot correlation maps and the stale/exit sweeps.
#[derive(Debug, Default, Clone)]
pub struct Reducer {
    corr: Correlation,
    /// Parents whose last Task drained on a source that infers child ends from
    /// one, or whose id-less Task ended on an [`ChildEndInference::AnyTaskEnd`]
    /// one, awaiting the deferred b1 cascade ([`B1_CASCADE_GRACE`]), which
    /// [`Self::fire_pending_b1_cascades`] fires or discards (#151).
    pending_b1_cascades: HashMap<AgentId, SystemTime>,

    next_label_n: u32,
    /// What [`Self::counting`] was given; `None` keeps no count.
    day_of: Option<fn(SystemTime) -> jiff::civil::Date>,
}

impl Reducer {
    /// A reducer with empty correlation state.
    pub fn new() -> Self {
        Self::default()
    }

    /// This reducer, keeping [`SceneState::today`]. `day_of` is an instant's
    /// date: the host's zone is the host's to give, and an injected `fn` keeps
    /// tests off the runner's.
    #[must_use]
    pub fn counting(mut self, day_of: fn(SystemTime) -> jiff::civil::Date) -> Self {
        self.day_of = Some(day_of);
        self
    }

    /// Whether each later event folds here as in `other`, on equal scenes.
    #[cfg(feature = "harness")]
    pub(crate) fn folds_alike(&self, other: &Self) -> bool {
        let Self {
            corr,
            pending_b1_cascades,
            next_label_n,
            // It dates `SceneState::today`, which the scenes compare.
            day_of: _,
        } = self;
        *corr == other.corr
            && *pending_b1_cascades == other.pending_b1_cascades
            && *next_label_n == other.next_label_n
    }

    /// Run the GC + exit-sweep without applying an event. Must be called
    /// periodically so exiting slots are reclaimed, deferred cascades fire and a
    /// day that has passed is retired even when no event arrives to drive `apply`.
    /// Keep the calls under `DEFAULT_POLL_INTERVAL` apart: a longer gap reads as
    /// the machine's sleep, which is no agent's silence.
    pub fn tick(&mut self, scene: &mut SceneState, now: SystemTime) {
        self.corr.gc(now);
        self.sweep_exited(scene, now);
        self.fire_pending_b1_cascades(scene, None, now);
        self.sweep_stale(scene, now);
        // Here, not at each reader: a device in another zone has no clock that
        // can say when this reducer's day ends.
        if let Some(day_of) = self.day_of
            && scene.today.is_some_and(|today| today.day != day_of(now))
        {
            scene.today = None;
        }
        // What no slot holds: a backlog marker, a gone slot's turns, which
        // `remove_agent_correlation` keeps through a revive, and a background
        // or dispatched child whose slot and parent's are both gone: their one
        // release.
        self.corr.turns.retain(|id| scene.agents.contains_key(id));
        self.corr
            .caught_up
            .retain(|id| scene.agents.contains_key(id));
        self.corr.background.retain(|child, parent| {
            scene.agents.contains_key(child) || scene.agents.contains_key(parent)
        });
        self.corr.dispatched.retain(|(parent, _), child| {
            scene.agents.contains_key(child) || scene.agents.contains_key(parent)
        });
    }

    /// Mark exiting every non-exiting slot whose source is NOT connected, then
    /// cascade to its subtree. Driven by the Sources panel's DISCONNECT toggle —
    /// an explicit user action, not transcript content, so it does NOT violate
    /// the "content never drives lifecycle" invariant. Already-exiting slots stay
    /// untouched so a re-reconcile can't reset their walkout clock.
    pub fn reconcile_connected(
        &self,
        scene: &mut SceneState,
        connected: &HashSet<String>,
        now: SystemTime,
    ) {
        let ids: Vec<AgentId> = scene
            .agents
            .values()
            .filter(|s| s.exiting_at.is_none() && !connected.contains(s.source.as_ref()))
            .map(|s| s.agent_id)
            .collect();
        scope::cascade_exit(scene, &ids, scope::StampSeed::Yes, now);
    }

    /// Fold one `AgentEvent` into the scene at `now`, tagged with the
    /// [`Transport`] it arrived on.
    pub fn apply(
        &mut self,
        scene: &mut SceneState,
        event: AgentEvent,
        now: SystemTime,
        from: Transport,
    ) {
        let id = event.agent_id();
        self.fold(scene, event, now, from);
        // The event can answer the newest request and leave an older one.
        if let Some(slot) = scene.agents.get_mut(&id) {
            fsm::reword_wait(slot, self.corr.action_requests.reason(&id));
        }
    }

    fn fold(
        &mut self,
        scene: &mut SceneState,
        event: AgentEvent,
        now: SystemTime,
        from: Transport,
    ) {
        let id = event.agent_id();
        let Preprocessed::Dispatch {
            observed,
            delegated,
        } = self.preprocess(scene, &event, id, now, from)
        else {
            return;
        };
        let ended_call = match &event {
            AgentEvent::ToolUseEnd {
                agent_id,
                tool_use_id: Some(call),
            } if observed.is_some_and(|o| o.rose) => Some((*agent_id, call.clone())),
            _ => None,
        };

        match event {
            AgentEvent::SessionStart {
                agent_id,
                source,
                session_id,
                cwd,
                parent_id,
            } => self.apply_session_start(
                scene,
                agent_id,
                IdentityCtx {
                    source: &source,
                    session_id: &session_id,
                    cwd: &cwd,
                },
                parent_id,
                from,
                now,
            ),
            // Delegation applies every Task-dispatch Start that names its call,
            // replays included.
            AgentEvent::ToolUseStart { .. } if delegated => {}
            AgentEvent::ToolUseStart {
                agent_id,
                tool_use_id,
                detail,
                copy_id,
            } => {
                let start = StartSeen {
                    ids: WireIds {
                        own: tool_use_id.as_deref(),
                        copy: copy_id.as_ref(),
                    },
                    detail: detail.as_ref(),
                    observed,
                };
                self.apply_tool_use_start(scene, agent_id, start, from, now);
            }
            // A call's End acts only on its record's rise, and never for a Task
            // delegation drained, which must not also end an id-less call the
            // parent shows: an End ends any shown call that names none.
            AgentEvent::ToolUseEnd { .. } if delegated || !observed.is_none_or(|o| o.rose) => {}
            AgentEvent::ToolUseEnd {
                agent_id,
                tool_use_id,
            } => {
                self.apply_tool_use_end(scene, agent_id, tool_use_id.as_deref(), now);
            }
            // Its call's record took its name and turn in the pre-pass, which
            // is all the pre-use of a call already over says.
            AgentEvent::ToolUsePending { .. } if !observed.is_some_and(|o| o.registered) => {}
            AgentEvent::ToolUsePending {
                agent_id,
                tool_use_id,
                ..
            } => self.end_other_asking_calls(scene, agent_id, &tool_use_id, now),
            AgentEvent::TurnStart { agent_id, turn } => {
                self.apply_turn_start(scene, agent_id, turn, from, now);
            }
            AgentEvent::TurnEnd { agent_id, turn } => {
                self.apply_turn_end(scene, agent_id, turn, now);
            }
            AgentEvent::TurnNamed { agent_id, turn } => {
                if scene.agents.contains_key(&agent_id) {
                    self.corr.turns.name(agent_id, turn);
                }
            }
            AgentEvent::UserActionRequest { .. } if !observed.is_none_or(|o| o.rose) => {}
            // The call whose end would answer it is over already: the listener
            // serves hooks concurrently, and this one came last.
            AgentEvent::UserActionRequest {
                agent_id,
                parent_tool_use_id: Some(parent),
                ..
            } if self.corr.calls.has_ended(&agent_id, &parent) => {}
            AgentEvent::UserActionRequest {
                agent_id,
                reason,
                tool_use_id,
                tool_name,
                turn,
                request_id: _,
                parent_tool_use_id,
                reviewer_may_decide,
                elicitation,
                asker,
            } => {
                if let Some((agent_id, about)) = self.who_asks(scene, agent_id, asker) {
                    let turns = self.corr.turns.place(&agent_id, turn.as_ref());
                    self.apply_user_action_request(
                        scene,
                        agent_id,
                        Raise {
                            id: tool_use_id.as_deref().or(about.as_deref()),
                            tool_name: tool_name.as_deref(),
                            turns: turns.as_ref(),
                            from,
                            parent: parent_tool_use_id.as_deref(),
                            reviewer_may_decide,
                            elicitation,
                            reason: reason.as_deref(),
                        },
                        now,
                    );
                }
            }
            AgentEvent::UserActionResolved { agent_id, by } => {
                self.apply_user_action_resolved(scene, agent_id, &by, now);
            }
            AgentEvent::Rename { agent_id, label } => {
                Self::apply_rename(scene, agent_id, &label, now);
            }
            AgentEvent::LabelHint { agent_id, label } => {
                Self::apply_label_hint(scene, agent_id, &label);
            }
            AgentEvent::ParentLink {
                agent_id,
                parent_id,
            } => {
                self.corr.background.insert(agent_id, parent_id);
                self.apply_parent_link(scene, agent_id, parent_id);
            }
            AgentEvent::SessionEnd { agent_id, as_child } => {
                self.apply_session_end(scene, agent_id, as_child, from, now);
            }
            AgentEvent::ProofOfLife { agent_id } => {
                self.apply_proof_of_life(scene, agent_id, now);
            }
            AgentEvent::Identity {
                agent_id,
                source,
                session_id,
                cwd,
                pid,
            } => {
                // Defaulted HERE because `IdentityCtx` BORROWS the path,
                // mirroring the `SessionStart` arm above.
                let cwd = cwd.as_deref().unwrap_or_else(|| std::path::Path::new(""));
                self.apply_identity(
                    scene,
                    agent_id,
                    IdentityCtx {
                        source: &source,
                        session_id: &session_id,
                        cwd,
                    },
                    pid,
                    from,
                    now,
                );
            }
            AgentEvent::ModelInfo {
                agent_id,
                model,
                effort,
            } => self.apply_model_info(
                scene,
                agent_id,
                ModelObservation {
                    model: model.as_deref(),
                    effort: effort.as_deref(),
                },
                now,
            ),
            AgentEvent::ModelHint { agent_id, model } => {
                if let Some(slot) = scene.agents.get_mut(&agent_id)
                    && !self.corr.model_set_by_info.contains(&agent_id)
                {
                    slot.model = Some(Arc::from(model));
                }
            }
            AgentEvent::Ultracode { agent_id, on } => {
                if let Some(slot) = scene.agents.get_mut(&agent_id) {
                    slot.ultracode = on;
                }
            }
            AgentEvent::Usage {
                agent_id,
                fresh_tokens,
                reading_id,
                copy_id,
            } => {
                let ids = WireIds {
                    own: reading_id.as_deref(),
                    copy: copy_id.as_ref(),
                };
                self.apply_usage(scene, agent_id, fresh_tokens, ids, from, now);
            }
            AgentEvent::Backlog {
                agent_id,
                replaying,
            } => {
                if replaying {
                    self.corr.caught_up.remove(&agent_id);
                } else {
                    self.corr.caught_up.insert(agent_id);
                }
            }
            AgentEvent::Dispatched {
                agent_id,
                parent_id,
                tool_use_id,
            } => {
                if self.corr.calls.has_ended(&parent_id, &tool_use_id) {
                    self.end_dispatched(scene, agent_id, parent_id, from, now);
                } else {
                    let call = (parent_id, Arc::from(tool_use_id));
                    self.corr.dispatched.insert(call, agent_id);
                }
            }
        }
        if let Some((parent, call)) = ended_call
            && let Some(child) = self.corr.dispatched.remove(&(parent, Arc::from(call)))
        {
            self.end_dispatched(scene, child, parent, from, now);
        }
    }

    /// The end of the call `parent` ran `child` by
    /// ([`AgentEvent::Dispatched`]): the child's end, but for a child its
    /// parent said runs on past the call.
    fn end_dispatched(
        &mut self,
        scene: &mut SceneState,
        child: AgentId,
        parent: AgentId,
        from: Transport,
        now: SystemTime,
    ) {
        if self.corr.background.get(&child) != Some(&parent) {
            self.apply_session_end(scene, child, true, from, now);
        }
    }

    /// The pre-pass every event runs before dispatch.
    fn preprocess(
        &mut self,
        scene: &mut SceneState,
        event: &AgentEvent,
        id: AgentId,
        now: SystemTime,
        from: Transport,
    ) -> Preprocessed {
        self.corr.gc(now);
        self.sweep_exited(scene, now);

        // `refresh_lineage` stamps the ACTOR too, yet the per-arm `last_event_at`
        // writes are NOT droppable: Rename and SessionStart never reach here.
        if event.is_turn_traffic() {
            scope::refresh_lineage(scene, id, now);
        }

        if from == Transport::Hook
            && scene
                .agents
                .get(&id)
                .and_then(caps_of)
                .is_some_and(|c| c.child_hooks_unnamed)
            && self.suppress_subagent_leak(scene, event, id, now)
        {
            return Preprocessed::Drop;
        }

        let observed = match Fact::of(event) {
            Some((call, fact)) => {
                // Its record would outlive any slot to forget it with.
                if !scene.agents.contains_key(&id) {
                    return Preprocessed::Drop;
                }
                let wire = match event {
                    AgentEvent::ToolUsePending { turn, .. } => turn.as_ref(),
                    _ => None,
                };
                let turns = self.corr.turns.place(&id, wire);
                let observed = self.corr.calls.observe(id, call, fact, from, turns);
                if observed.registered {
                    self.corr.action_requests.join(id, call, &self.corr.calls);
                }
                Some(observed)
            }
            None => None,
        };

        let delegated = self.apply_delegation(scene, event, observed, now, from);

        // After delegation, or a cancelling dispatch at the grace boundary evicts
        // its own live subtree; and a payload's registration lands ahead of its
        // dispatch start, so firing on it would evict the subtree that start
        // keeps alive.
        if event.is_turn_traffic() {
            self.fire_pending_b1_cascades(scene, starts_untracked_task(event), now);
        }

        Preprocessed::Dispatch {
            observed,
            delegated,
        }
    }

    /// The `ToolUseStart` arm, for a Start delegation left to it.
    /// Only a start that raises its call's record ([`Observed::rose`]), or one
    /// naming no call, runs the call, and one the agent's requests hold back
    /// ([`ActionRequests::start`](crate::state::requests::ActionRequests::start))
    /// only counts: a RequiresAction slot shows no call. A start that answers the
    /// last of them shows its call's own item, whether or not it raised it.
    fn apply_tool_use_start(
        &mut self,
        scene: &mut SceneState,
        agent_id: AgentId,
        start: StartSeen<'_>,
        from: Transport,
        now: SystemTime,
    ) {
        let StartSeen {
            ids,
            detail,
            observed,
        } = start;
        if !detail.is_some_and(ToolDetail::is_task) {
            let counts = observed.is_none_or(|o| o.counts);
            self.count_call(scene, agent_id, ids.copy, counts, from, now);
        }
        let rose = observed.is_none_or(|o| o.rose);
        let first_here = observed.is_some_and(|o| o.first_here);
        if !self.start_shows(agent_id, rose, first_here, from) {
            return;
        }
        let shown = ids
            .own
            .and_then(|call| self.corr.calls.in_flight(&agent_id, call))
            .unwrap_or_else(|| ToolUse::started(ids.own.map(Arc::from), detail));
        if let Some(slot) = scene.agents.get_mut(&agent_id) {
            fsm::enter_running(slot, shown, now);
        }
    }

    /// Whether a start shows its call. One that raised its call's record
    /// (`rose`) runs unless a request holds it back; one that did not shows its
    /// call only by answering the standing wait, which takes only its call's
    /// first start on its transport, `on` (`first_here`).
    fn start_shows(
        &mut self,
        agent_id: AgentId,
        rose: bool,
        first_here: bool,
        on: Transport,
    ) -> bool {
        let requests = &mut self.corr.action_requests;
        (rose || (first_here && requests.contains(&agent_id))) && requests.start(agent_id, on)
    }

    /// Count a tool call at its record's first start (`counts`), a start after
    /// its end included, and under a copy id only for the agent that counts it
    /// ([`CopyHolders::claim`](crate::state::correlation::CopyHolders::claim)),
    /// which every start but a Task's claims; a start naming no call counts
    /// every time.
    fn count_call(
        &mut self,
        scene: &mut SceneState,
        agent_id: AgentId,
        copy: Option<&CopyId>,
        counts: bool,
        from: Transport,
        now: SystemTime,
    ) {
        let Some(slot) = scene.agents.get_mut(&agent_id) else {
            return;
        };
        let mine = self.corr.call_holders.claim(&slot.source, agent_id, copy);
        if counts && mine {
            slot.tool_call_count += 1;
            if let Some(today) = self.today_of(&mut scene.today, agent_id, from, now) {
                today.tool_calls = today.tool_calls.saturating_add(1);
            }
        }
    }

    /// The count an event of `agent_id`'s arriving on `from` adds to, which a
    /// first event after midnight zeroes; `None` when none is kept or the event
    /// may be a replay. A hook is live; anything else waits on
    /// [`AgentEvent::Backlog`].
    fn today_of<'s>(
        &self,
        today: &'s mut Option<Today>,
        agent_id: AgentId,
        from: Transport,
        now: SystemTime,
    ) -> Option<&'s mut Today> {
        let day_of = self.day_of?;
        if from != Transport::Hook && !self.corr.caught_up.contains(&agent_id) {
            return None;
        }
        let day = day_of(now);
        if today.is_none_or(|today| today.day != day) {
            *today = Some(Today::new(day, 0, 0));
        }
        today.as_mut()
    }

    /// The pre-use of pending `call` ends each other asking call, which it
    /// proves over, as its own end would
    /// ([`SourceCaps::asking_calls_run_alone`]): one from another turn too,
    /// since a codex cell can outlive its own
    /// (`codex-rs/core/src/tools/code_mode/mod.rs:377` at rust-v0.180.0).
    fn end_other_asking_calls(
        &mut self,
        scene: &mut SceneState,
        agent_id: AgentId,
        call: &str,
        now: SystemTime,
    ) {
        let Some(source) = (scene.agents.get(&agent_id))
            .and_then(|slot| crate::source::registry::descriptor_for(&slot.source))
            .filter(|source| source.caps().asking_calls_run_alone)
        else {
            return;
        };
        let over: Vec<Arc<str>> = (self.corr.calls.pending(&agent_id))
            .filter(|p| **p.call != *call && p.tool_name.is_some_and(|tool| source.asks(tool)))
            .map(|p| Arc::clone(p.call))
            .collect();
        for asked in over {
            self.corr.calls.end(&agent_id, &asked);
            self.apply_tool_use_end(scene, agent_id, Some(&asked), now);
        }
    }

    /// The `ToolUseEnd` arm, for an End delegation left to it. It settles the
    /// slot when it answers the last of its requests, or ends the call the slot
    /// shows: the one it names, or any when the slot's names none. An end naming
    /// no call never ends a named one.
    fn apply_tool_use_end(
        &mut self,
        scene: &mut SceneState,
        agent_id: AgentId,
        call: Option<&str>,
        now: SystemTime,
    ) {
        let resolved = (self.corr.action_requests).answer(agent_id, Seen::End(call));
        let ends_item = scene
            .agents
            .get(&agent_id)
            .is_some_and(|slot| match &slot.state {
                ActivityState::Running {
                    item:
                        Some(ToolUse {
                            tool_use_id: Some(shown),
                            ..
                        }),
                } => call == Some(&**shown),
                _ => true,
            });
        self.end_item(scene, agent_id, resolved, ends_item, now);
    }

    /// The `TurnStart` arm: the turn scopes the agent's later requests and
    /// calls, and on a source that brackets its turns an Idle agent works. A
    /// thread runs one turn at a time, so a start of another turn ends the open
    /// one.
    fn apply_turn_start(
        &mut self,
        scene: &mut SceneState,
        agent_id: AgentId,
        turn: TurnKey,
        from: Transport,
        now: SystemTime,
    ) {
        let Some(slot) = scene.agents.get(&agent_id) else {
            return;
        };
        let brackets = brackets_turns(slot);
        // On a walking-out child its own turn end ends, a turn opens only in
        // the next life its start brings back here: the hook's start may come
        // later, or, in a replay at first sight, never, and its revive would
        // close a turn opened on the walking-out slot and lose that turn's end.
        if slot.exiting_at.is_some() && ends_with_own_turn(slot) {
            let attempt = Attempt {
                kind: AttemptKind::NextTurn,
                parent: slot.parent_id,
            };
            let revives = self.corr.turns.opens(agent_id, &turn)
                && self.authorizes(scene, agent_id, attempt, from, now)
                    == (Verdict::Enrich { revive: true });
            if !revives {
                return;
            }
            self.revive_in_place(scene, agent_id, now);
        }
        let Start::Opened { superseded } = self.corr.turns.start(agent_id, turn) else {
            return;
        };
        if let Some(open) = superseded {
            let resolved = self.close_turn(agent_id, Some(&open), End::Applied);
            self.end_item(scene, agent_id, resolved, true, now);
        }
        if brackets && let Some(slot) = scene.agents.get_mut(&agent_id) {
            fsm::enter_turn(slot, now);
        }
    }

    /// The `TurnEnd` arm: the agent's work ends, unless the ledger finds the
    /// end [`End::Stale`]; it ends a child as [`ChildEndInference::OwnTurnEnd`]
    /// says.
    fn apply_turn_end(
        &mut self,
        scene: &mut SceneState,
        agent_id: AgentId,
        turn: Option<TurnKey>,
        now: SystemTime,
    ) {
        let Some(brackets) = scene.agents.get(&agent_id).map(|slot| {
            if brackets_turns(slot) {
                Brackets::OneStream
            } else {
                Brackets::Split
            }
        }) else {
            return;
        };
        let end = self.corr.turns.end(agent_id, turn.as_ref(), brackets);
        let resolved = self.close_turn(agent_id, turn.as_ref(), end);
        let applies = end != End::Stale;
        self.end_item(scene, agent_id, resolved, applies, now);
        let no_turn_named_ahead = applies && self.corr.turns.named(&agent_id).is_none();
        if no_turn_named_ahead
            && let Some(slot) = scene.agents.get_mut(&agent_id)
            && ends_with_own_turn(slot)
        {
            self.corr.note_own_turn_end(agent_id, now);
            // The child alone: a running grandchild ends on its own turn end.
            fsm::mark_exiting(slot, now);
        }
    }

    /// The `end` of `turn`: it ends the calls of the turns it closes, and returns
    /// whether it answers the last standing request.
    fn close_turn(&mut self, agent_id: AgentId, turn: Option<&TurnKey>, end: End) -> bool {
        let closing = self.corr.turns.closing(&agent_id, turn, end);
        self.corr
            .calls
            .end_turn(&agent_id, |turns| closing.closes(turns));
        (self.corr.action_requests).answer(agent_id, Seen::TurnEnd(closing))
    }

    /// Settle the slot when the last of its requests was answered or the call it
    /// shows ended; a dispatch naming no call, which the call ledger never
    /// tracked, ends its subtree with it.
    fn end_item(
        &mut self,
        scene: &mut SceneState,
        agent_id: AgentId,
        resolved: bool,
        ends_item: bool,
        now: SystemTime,
    ) {
        if let Some(slot) = scene.agents.get_mut(&agent_id) {
            let ends_item = ends_item && matches!(slot.state, ActivityState::Running { .. });
            if ends_item
                && shows_untracked_task(slot)
                && child_end_inference(slot).dispatch_end_ends_child(false)
            {
                self.pending_b1_cascades.insert(agent_id, now);
            }
            if resolved || ends_item {
                let ctx = self.settle_ctx(slot);
                fsm::settle(slot, ctx, now);
            }
            slot.last_event_at = now;
        }
    }

    /// What `slot`'s settle lands on: its newest call still in flight, a Task
    /// included, or its open turn where its source shows one.
    fn settle_ctx(&self, slot: &AgentSlot) -> SettleCtx {
        let id = &slot.agent_id;
        SettleCtx {
            in_flight: self.corr.calls.newest_in_flight(id),
            turn_shown: brackets_turns(slot) && self.corr.turns.open(id).is_some(),
        }
    }

    /// [`CallLedger::pending_in`](crate::state::calls::CallLedger::pending_in), by call id.
    #[cfg(test)]
    pub(crate) fn pending_in(&self, id: &AgentId, turn: Option<&TurnKey>) -> Vec<String> {
        let pending = self.corr.calls.pending_in(id, turn);
        pending.map(|p| p.call.to_string()).collect()
    }

    /// The agent that raises a request whose wire names `named`, and the call
    /// `asker` says it is about; `None` where an agent below already raised it.
    fn who_asks(
        &self,
        scene: &SceneState,
        named: AgentId,
        asker: Asker,
    ) -> Option<(AgentId, Option<Arc<str>>)> {
        let tree = || scope::ScopeTree::of(&scene.agents);
        let present = |slot: &AgentSlot| slot.exiting_at.is_none();
        match asker {
            Asker::Named => Some((named, None)),
            // A request the wire raises in no other way (a sandboxed command's
            // network host, https://code.claude.com/docs/en/hooks#permissionrequest)
            // is dropped too while an agent below asks: nothing tells it apart.
            Asker::NamedOrBelow => {
                let asks = |slot: &AgentSlot| present(slot) && requires_action(slot);
                let asked_below = tree().ancestors_of(asks).contains(&named);
                (!asked_below).then_some((named, None))
            }
            Asker::SoleUnanswered => {
                let below = tree().descendants_of(|slot| slot.agent_id == named);
                let mut unanswered = (below.into_iter().chain([named]))
                    .filter(|id| scene.agents.get(id).is_some_and(present))
                    .filter_map(|id| Some((id, self.corr.calls.unanswered(&id)?)));
                Some(match (unanswered.next(), unanswered.next()) {
                    (Some((agent, call)), None) => (agent, Some(call)),
                    // Of several, nothing says which asks, the order of their
                    // calls included: their prompts open one at a time, each with
                    // its notice
                    // (<https://github.com/xai-org/grok-build/blob/2bdd1d6a6369de0e8c68132ea4539e9abd9e14a8/crates/codegen/xai-grok-workspace/src/permission/manager/mod.rs#L1361-L1371>).
                    _ => (named, None),
                })
            }
        }
    }

    fn apply_user_action_request(
        &mut self,
        scene: &mut SceneState,
        agent_id: AgentId,
        raise: Raise<'_>,
        now: SystemTime,
    ) {
        if let Some(slot) = scene.agents.get_mut(&agent_id) {
            let turns = &self.corr.turns;
            let reviewed = (raise.turns).is_some_and(|t| turns.is_reviewed(&agent_id, &t.own));
            if raise.reviewer_may_decide && reviewed {
                return;
            }
            let requests = &mut self.corr.action_requests;
            requests.raise(agent_id, raise, &self.corr.calls);
            fsm::enter_requires_action(slot, requests.reason(&agent_id), now);
        }
    }

    /// The `UserActionResolved` arm: it settles a slot it answers, and ends no
    /// item; an approval shows the call it resumes, whatever started since.
    fn apply_user_action_resolved(
        &mut self,
        scene: &mut SceneState,
        agent_id: AgentId,
        by: &Resolution,
        now: SystemTime,
    ) {
        match by {
            Resolution::Reviewer(turn) => self.corr.turns.review(agent_id, turn.clone()),
            Resolution::Answered => self.corr.calls.answer(&agent_id),
            Resolution::SubagentStarted => {
                if let Some(dispatch) = self.corr.calls.answer_dispatch(&agent_id) {
                    let approved = Resolution::Approved(dispatch.to_string());
                    self.apply_user_action_resolved(scene, agent_id, &approved, now);
                }
                return;
            }
            Resolution::Turn(_) | Resolution::Approved(_) | Resolution::Elicitation => {}
        }
        if !(self.corr.action_requests).answer(agent_id, Seen::Resolved(by)) {
            return;
        }
        // omp writes a gated call's block before its approval request (the
        // `approve-hermetic` recording, lines 8 and 10), so the call is in flight.
        if let Resolution::Approved(call) = by
            && let Some(item) = self.corr.calls.in_flight(&agent_id, call)
            && let Some(slot) = scene.agents.get_mut(&agent_id)
        {
            fsm::enter_running(slot, item, now);
            return;
        }
        self.end_item(scene, agent_id, true, false, now);
    }

    fn apply_rename(scene: &mut SceneState, agent_id: AgentId, label: &str, now: SystemTime) {
        if let Some(slot) = scene.agents.get_mut(&agent_id) {
            let label = classify_rename(label, &slot.source);
            fsm::rename(slot, label, now);
        }
    }

    /// Minted as a `Rename` is, so a slot brought back carries the label its
    /// transcript last gave it. No liveness: the start it rides behind already
    /// wrote that.
    fn apply_label_hint(scene: &mut SceneState, agent_id: AgentId, label: &str) {
        if let Some(slot) = scene.agents.get_mut(&agent_id) {
            let label = classify_rename(label, &slot.source);
            if slot.label.yields_to_hint(&label) {
                slot.label = label;
            }
        }
    }

    fn apply_session_end(
        &mut self,
        scene: &mut SceneState,
        agent_id: AgentId,
        as_child: bool,
        from: Transport,
        now: SystemTime,
    ) {
        self.corr.note_end(agent_id, from, as_child, now);
        scope::cascade_exit(scene, &[agent_id], scope::StampSeed::Yes, now);
    }

    /// The `ProofOfLife` arm — #220: refresh the sweep exemption, and NOTHING
    /// else. No registration (this only vouches for already-visible slots),
    /// no state change, no `last_event_at` refresh. An exiting slot is left
    /// alone so the vouch can't tug against SessionEnd/cascade_exit.
    fn apply_proof_of_life(&mut self, scene: &SceneState, agent_id: AgentId, now: SystemTime) {
        if scene
            .agents
            .get(&agent_id)
            .is_some_and(|s| s.exiting_at.is_none())
        {
            self.corr.recent_proof_of_life.insert(agent_id, now);
        }
    }

    /// The `ParentLink` arm.
    fn apply_parent_link(&mut self, scene: &mut SceneState, agent_id: AgentId, parent: AgentId) {
        let Some(slot) = scene.agents.get(&agent_id) else {
            return;
        };
        let ctx = IdentityCtx {
            source: &slot.source,
            session_id: &slot.session_id,
            cwd: &slot.cwd,
        };
        let Some(parent) = self.resolve_parent_link(scene, agent_id, ctx, Some(parent)) else {
            return;
        };
        if let Some(slot) = scene.agents.get_mut(&agent_id) {
            link_existing(&mut self.corr, slot, parent);
        }
    }

    /// The `Identity` arm — #221: the identity context a hook decoder attaches
    /// ahead of an event that may be its session's first sight. Register-or-
    /// back-fill, NOTHING else: no label change, no activity-state change, no
    /// `last_event_at` refresh. The paired event right behind it carries those.
    fn apply_identity(
        &mut self,
        scene: &mut SceneState,
        agent_id: AgentId,
        ctx: IdentityCtx,
        pid: Option<crate::source::PidIdentity>,
        from: Transport,
        now: SystemTime,
    ) {
        // No in-tree JSONL path emits Identity today; the guard IS the
        // boundary, not dead code: a transcript line can be a historical replay.
        if from != Transport::Hook {
            tracing::debug!(?agent_id, "ignoring Identity on a non-hook transport");
            return;
        }
        if let Some(slot) = scene.agents.get_mut(&agent_id) {
            backfill_cwd(slot, ctx.cwd);
            // A pid-less Identity must never DOWNGRADE a cached Some (e.g. an
            // opencode plugin event following a shim-stamped one).
            if pid.is_some() {
                slot.pid = pid;
            }
            // Identity is hook-only, so the process is alive: a JSONL-seeded
            // unknown-cwd flag must not keep `STALE_UNKNOWN_CWD_TIMEOUT` armed.
            slot.unknown_cwd = false;
        } else {
            let attempt = self.attempt(agent_id, AttemptKind::Identity, None);
            if let Verdict::Create = self.authorizes(scene, agent_id, attempt, from, now) {
                let parent = self.resolve_parent_link(scene, agent_id, ctx, attempt.parent);
                let slot = self.register_and_link(scene, agent_id, ctx, parent, now);
                slot.unknown_cwd = false;
                if pid.is_some() {
                    slot.pid = pid;
                }
            }
        }
    }

    /// Updates an EXISTING slot only; a model line must never register a
    /// session. Legitimate on BOTH transports: model/effort are wire data, not
    /// liveness. Known cosmetic residual: a first-sight replay stamps the last
    /// level it reads with apply-time `now`, so a session idle past the TTL
    /// shows that level for one more TTL.
    fn apply_model_info(
        &mut self,
        scene: &mut SceneState,
        agent_id: AgentId,
        obs: ModelObservation<'_>,
        now: SystemTime,
    ) {
        if let Some(slot) = scene.agents.get_mut(&agent_id) {
            if let Some(m) = obs.model {
                // Even when it equals the hint it confirms.
                self.corr.model_set_by_info.insert(agent_id);
                if slot.model.as_deref() != Some(m) {
                    slot.model = Some(Arc::from(m));
                }
            }
            if let Some(e) = obs.effort {
                slot.effort = Some(crate::state::EffortObservation::new(Arc::from(e), now));
            }
        }
    }

    /// The `Usage` arm — updates an EXISTING slot only, the `ModelInfo`
    /// posture, once per named reading. Saturating so a hostile/corrupt
    /// transcript can't overflow it.
    fn apply_usage(
        &mut self,
        scene: &mut SceneState,
        agent_id: AgentId,
        fresh_tokens: u64,
        ids: WireIds<'_>,
        from: Transport,
        now: SystemTime,
    ) {
        let Some(slot) = scene.agents.get_mut(&agent_id) else {
            return;
        };
        // Both record the reading whatever the other answers.
        let mine = (self.corr.reading_holders).claim(&slot.source, agent_id, ids.copy);
        let new = self.corr.counted_readings.first(agent_id, ids.own);
        if mine && new {
            slot.tokens_used = slot.tokens_used.saturating_add(fresh_tokens);
            slot.last_usage = Some(crate::state::UsageObservation::new(fresh_tokens, now));
            if let Some(today) = self.today_of(&mut scene.today, agent_id, from, now) {
                today.tokens = today.tokens.saturating_add(fresh_tokens);
            }
        }
    }

    /// The `SessionStart` arm.
    fn apply_session_start(
        &mut self,
        scene: &mut SceneState,
        agent_id: AgentId,
        ctx: IdentityCtx,
        parent_id: Option<AgentId>,
        from: Transport,
        now: SystemTime,
    ) {
        let attempt = self.attempt(agent_id, AttemptKind::Start, parent_id);
        let verdict = self.authorizes(scene, agent_id, attempt, from, now);
        if let Verdict::Refuse(refusal) = verdict {
            refusal.log_start(agent_id, ctx, attempt.parent);
            return;
        }
        let parent_id = self.resolve_parent_link(scene, agent_id, ctx, attempt.parent);
        if let Verdict::Enrich { revive } = verdict {
            self.enrich_existing_start(scene, agent_id, ctx, parent_id, revive, now);
        } else {
            self.register_and_link(scene, agent_id, ctx, parent_id, now);
        }
    }

    fn attempt(&self, id: AgentId, kind: AttemptKind, named: Option<AgentId>) -> Attempt {
        Attempt {
            kind,
            parent: named
                .or_else(|| self.corr.remembered_parent(id))
                .or_else(|| self.corr.background.get(&id).copied()),
        }
    }

    /// What `attempt`, arriving on `from`, may do to `id`'s slot: the ONE
    /// creation-polarity decision every registering arm applies. Parent
    /// cycles are structure, not authority, and stay out.
    fn authorizes(
        &self,
        scene: &SceneState,
        id: AgentId,
        attempt: Attempt,
        from: Transport,
        now: SystemTime,
    ) -> Verdict {
        let corr = &self.corr;
        let starts_fresh = attempt.kind == AttemptKind::Start && attempt.parent.is_none();
        // A transcript's first sight proves only that a file exists: codex
        // writes its rollout at exit, after its hook end.
        let revival_owned =
            starts_fresh && from != Transport::Hook && corr.hook_owns_revival(id, now);
        let parent_lives =
            |p: &AgentId| scene.agents.get(p).is_some_and(|s| s.exiting_at.is_none());
        if let Some(slot) = scene.agents.get(&id) {
            // An exiting root revives on a fresh start, an exiting child on a
            // hook start under a live parent or on its own next turn under one
            // that lives or has no slot yet: a late duplicate can't un-exit a
            // cascaded subagent.
            let revive = slot.exiting_at.is_some()
                && match attempt.kind {
                    AttemptKind::Start if starts_fresh => {
                        slot.parent_id.is_none() && !revival_owned
                    }
                    // An end that landed on the walking-out slot is a turn whose
                    // own Start is still to come, reordered (#242).
                    AttemptKind::Start => {
                        from == Transport::Hook
                            && slot.parent_id.as_ref().is_some_and(parent_lives)
                            && slot
                                .exiting_at
                                .is_some_and(|exit| !corr.child_ended_since(id, exit))
                    }
                    // Its CLI's record that it works again, read after the turn
                    // end that walked it out on the transcript that wrote both,
                    // in order. Under a parent walking out, cascaded or not, it
                    // stays out, as that parent's sweep would leave it behind;
                    // one with no slot yet is a root a startup scan lists after it.
                    AttemptKind::NextTurn => {
                        corr.last_end_was_own_turn(id)
                            && slot.parent_id.as_ref().is_some_and(|p| {
                                scene.agents.get(p).is_none_or(|s| s.exiting_at.is_none())
                            })
                    }
                    AttemptKind::Identity => false,
                };
            return Verdict::Enrich { revive };
        }
        // A hook, or a transcript's line read after an end that same
        // transcript wrote, which delivers its lines in order.
        let after_end = from == Transport::Hook || corr.last_end_was_own_turn(id);
        let refusal = match attempt.kind {
            AttemptKind::Start if starts_fresh => revival_owned.then_some(Refusal::HookOwnsRevival),
            // #242: hook deliveries ride per-connection tasks, so an end can be
            // DECODED ahead of its life's trailing events. A start `after_end`
            // past the walkout is the child's next turn, judged below: the
            // slot's own revive covered the window before it.
            _ if corr.ended_within_straggler_window(id, now)
                && !(after_end
                    && attempt.kind == AttemptKind::Start
                    && corr.child_ended_before(id, now, EXIT_GRACE_WINDOW)) =>
            {
                Some(Refusal::Straggler)
            }
            // #244: inside the child gate a re-registration is the dead child's
            // late first sight, unless it comes `after_end` under a parent that
            // still lives.
            _ => match corr.recent_child_end(id, now) {
                None => None,
                // The CLI starting the child again (a CC resume, a codex
                // child's next turn), under a parent that still lives: one
                // walking out would leave behind a slot registered now. A codex
                // child's parent with no slot is gone, since its rollout
                // registers in the scan that registered this child, its process
                // holding both open.
                Some(_) if after_end && attempt.parent.as_ref().is_some_and(parent_lives) => None,
                Some(_) => Some(Refusal::ChildEnded),
            },
        };
        refusal.map_or(Verdict::Create, Verdict::Refuse)
    }

    /// The parent a link applies, `None` for a slot already linked:
    /// the ONE seam where `parent_id` is set or enriched, so no arm re-parents a
    /// slot and a cycle can never EXIST. A link that would close one (#240) is
    /// refused, a poisoned memory degrading to parentless.
    fn resolve_parent_link(
        &self,
        scene: &SceneState,
        agent_id: AgentId,
        ctx: IdentityCtx,
        parent_id: Option<AgentId>,
    ) -> Option<AgentId> {
        // Before the cycle check, so a duplicate's bad parent stays quiet.
        if scene
            .agents
            .get(&agent_id)
            .is_some_and(|slot| slot.parent_id.is_some())
        {
            return None;
        }
        parent_id.filter(|&p| {
            let cycle = scope::would_create_cycle(&scene.agents, agent_id, p);
            if cycle {
                tracing::warn!(
                    ?agent_id,
                    proposed_parent = ?p,
                    session_id = ?ctx.session_id,
                    cwd = ?ctx.cwd,
                    "refused parent_id link — it would close a parent cycle; degrading to parentless"
                );
            }
            !cycle
        })
    }

    /// Fold a duplicate or late `SessionStart` into an EXISTING slot. A
    /// pending parent link is applied ONCE — never re-parented — and revives a
    /// live slot's lifecycle (#244/#246). A duplicate is genuine liveness
    /// (Codex/Reasonix re-emit one per `UserPromptSubmit`), and an exiting slot
    /// resurrects when `revive`.
    fn enrich_existing_start(
        &mut self,
        scene: &mut SceneState,
        agent_id: AgentId,
        ctx: IdentityCtx,
        parent_id: Option<AgentId>,
        revive: bool,
        now: SystemTime,
    ) {
        let slot = scene
            .agents
            .get_mut(&agent_id)
            .expect("Verdict::Enrich is returned only for an existing slot");
        if let Some(p) = parent_id {
            link_existing(&mut self.corr, slot, p);
        }
        // A slot can exist with a MISSING cwd: an `Identity` may name none, and a
        // Codex revive ghost has an empty one.
        if let Some(base) = backfill_cwd(slot, ctx.cwd) {
            // `base` BYPASSES the `cwd_basename_label` chokepoint, so the
            // same decode-boundary cap is applied here.
            let derived = crate::state::SlotLabel::cwd_derived(crate::state::SlotLabel::join(
                label_prefix_for(&slot.source),
                &crate::source::decoder::ellipsize(
                    base,
                    crate::source::decoder::MAX_DECODED_FIELD_CHARS,
                ),
            ));
            if slot.label.yields_to(&derived) {
                slot.label = derived;
            }
        }
        slot.last_event_at = now;
        if revive {
            self.revive_in_place(scene, agent_id, now);
        }
    }

    /// Bring `agent_id`'s exiting slot back where it stands, as a new life.
    fn revive_in_place(&mut self, scene: &mut SceneState, agent_id: AgentId, now: SystemTime) {
        let Some(slot) = scene.agents.get_mut(&agent_id) else {
            return;
        };
        // Seating skips one walking out, so a desk may have freed mid-exit.
        let seat = slot.desk.is_none();
        // Route through fsm so an in-flight Running span folds into
        // `running_ms` — a direct `state = Idle` here silently dropped it.
        fsm::resurrect_in_place(slot, now);
        // Retire the dead life's correlation as `sweep_exited` would have;
        // `recent_proof_of_life` deliberately SURVIVES a resurrect.
        self.remove_agent_correlation(&agent_id);
        if let Some(p) = slot.parent_id {
            self.corr.link_applied_parent(agent_id, p, LinkedLife::Live);
        }
        if seat {
            scene.seat_unseated(|_| true, |_| Some(now));
        }
    }

    /// [`Reducer::register_slot`], recording the link it applies.
    fn register_and_link<'s>(
        &mut self,
        scene: &'s mut SceneState,
        id: AgentId,
        ctx: IdentityCtx,
        parent: Option<AgentId>,
        now: SystemTime,
    ) -> &'s mut AgentSlot {
        if let Some(p) = parent {
            self.corr.link_applied_parent(id, p, LinkedLife::Live);
        }
        self.register_slot(scene, id, ctx, parent, now)
    }

    /// The slot-creation half of the `SessionStart` and `Identity` arms, so both
    /// run the same seating and label derivation. A slot no desk is free for
    /// still registers, unseated.
    fn register_slot<'s>(
        &mut self,
        scene: &'s mut SceneState,
        agent_id: AgentId,
        ctx: IdentityCtx,
        parent_id: Option<AgentId>,
        now: SystemTime,
    ) -> &'s mut AgentSlot {
        let IdentityCtx {
            source,
            session_id,
            cwd,
        } = ctx;
        // A hook-only source has no JSONL Rename — its prefix is minted here.
        let prefix = label_prefix_for(source);
        // The cwd is hook/transcript CONTENT — the `cwd_basename_label`
        // chokepoint caps the label at the decode boundary.
        let named = crate::source::decoder::cwd_basename_label(prefix, cwd);
        let has_cwd = named.is_some();
        let label = match named {
            Some(l) => crate::state::SlotLabel::cwd_derived(l),
            None => {
                // Only an unknown-cwd ghost consumes an ordinal, so labels stay
                // contiguous instead of skipping the preceding named sessions.
                self.next_label_n += 1;
                crate::state::SlotLabel::ordinal_ghost(format!("{prefix}#{}", self.next_label_n))
            }
        };
        // Same-cwd sessions are disambiguated at render time, not with a `·xxxx`.
        scene.agents.insert(
            agent_id,
            AgentSlot {
                agent_id,
                source: Arc::<str>::from(source),
                session_id: Arc::<str>::from(session_id),
                cwd: Arc::<std::path::Path>::from(cwd),
                label,
                state: ActivityState::Idle,
                state_started_at: now,
                last_event_at: now,
                created_at: now,
                arrived_at: None,
                exiting_at: None,
                desk: None,
                tool_call_count: 0,
                running_ms: 0,
                // A PARENTED slot came from an explicit subagent signal (e.g.
                // Copilot's `subagent.started`, whose payload carries no cwd).
                unknown_cwd: !has_cwd && parent_id.is_none(),
                parent_id,
                pid: None,
                model: None,
                effort: None,
                ultracode: false,
                tokens_used: 0,
                last_usage: None,
            },
        );
        // The local office walks in every slot it seats, a replay's included.
        scene.seat_unseated(|_| true, |_| Some(now));
        scene
            .agents
            .get_mut(&agent_id)
            .expect("the slot was inserted above")
    }

    /// Hook transport only, on a source whose child hooks arrive unnamed under
    /// the parent's key: with any Task in flight, a hook ToolUseStart/End, its
    /// pre-use or a turn bracket for this AgentId is the child's work, so it is
    /// dropped, but for the Task's own PostToolUse and a request member's end.
    fn suppress_subagent_leak(
        &mut self,
        scene: &mut SceneState,
        event: &AgentEvent,
        id: AgentId,
        now: SystemTime,
    ) -> bool {
        let calls = &self.corr.calls;
        let in_task = calls.any_task_in_flight(&id);
        let is_member =
            |call: Option<&str>| call.is_some_and(|t| self.corr.action_requests.is_member(&id, t));
        let suppress = match event {
            // A member's start or pre-use too, so it counts alike whichever side
            // of its gate it lands.
            AgentEvent::ToolUseStart { .. } | AgentEvent::ToolUsePending { .. } => in_task,
            // The Task's own end (its tool_use_id matches) drains it, and a
            // member's is the outcome of the wait the parent shows (#951), which
            // eating would strand in RequiresAction until the parent's next own
            // event or the stale sweep.
            AgentEvent::ToolUseEnd { tool_use_id, .. } => {
                let is_task_self_end =
                    (tool_use_id.as_deref()).is_some_and(|t| calls.is_task_in_flight(&id, t));
                in_task && !is_task_self_end && !is_member(tool_use_id.as_deref())
            }
            AgentEvent::TurnStart { .. } | AgentEvent::TurnEnd { .. } => in_task,
            _ => false,
        };
        // A dropped end may be the parent's own call's, whose start was kept;
        // a child's call never registered, its start dropped too.
        if suppress
            && let AgentEvent::ToolUseEnd {
                tool_use_id: Some(call),
                ..
            } = event
        {
            self.corr.calls.end(&id, call);
        }
        if suppress
            && (self.corr.action_requests).answer(id, Seen::ChildResumed(&self.corr.calls))
            && let Some(slot) = scene.agents.get_mut(&id)
        {
            let ctx = self.settle_ctx(slot);
            fsm::settle(slot, ctx, now);
        }
        suppress
    }

    /// Delegation over the Tasks the call ledger holds in flight: marks the
    /// parent Running("Delegating") when its Task start shows
    /// ([`Self::start_shows`]) so it doesn't look asleep while subagents work.
    /// b1 subagent-completion inference, where [`ChildEndInference`] says so:
    /// a drained parent Task means the subtree returned — cascade EXIT to the
    /// DESCENDANTS, not the parent, so they leave before
    /// [`STALE_IDLE_TIMEOUT`]. Returns whether it applied `event`: every Task
    /// dispatch Start that names its call, and the End that drained one.
    fn apply_delegation(
        &mut self,
        scene: &mut SceneState,
        event: &AgentEvent,
        observed: Option<Observed>,
        now: SystemTime,
        from: Transport,
    ) -> bool {
        match event {
            AgentEvent::ToolUseStart {
                agent_id,
                tool_use_id: Some(tuid),
                detail: Some(d),
                ..
            } if d.is_task() => {
                let rose = observed.is_some_and(|o| o.rose);
                let first_here = observed.is_some_and(|o| o.first_here);
                if self.start_shows(*agent_id, rose, first_here, from)
                    && let Some(slot) = scene.agents.get_mut(agent_id)
                {
                    fsm::enter_delegating(slot, Some(Arc::<str>::from(tuid.as_str())), now);
                }
                true
            }
            AgentEvent::ToolUseEnd {
                agent_id,
                tool_use_id: Some(tuid),
            } if observed.is_some_and(|o| o.drained) => {
                // The drain skips the main arm, so it retires this member
                // itself, and answers the request a denied dispatch's End
                // is the outcome of.
                let answered = (self.corr.action_requests).answer(*agent_id, Seen::Drained(tuid));
                let none_left = !self.corr.calls.any_task_in_flight(agent_id);
                if let Some(slot) = scene.agents.get_mut(agent_id) {
                    slot.last_event_at = now;
                    if none_left && child_end_inference(slot).dispatch_end_ends_child(true) {
                        self.pending_b1_cascades.insert(*agent_id, now);
                    }
                    // A parent showing its own call keeps it for that
                    // call's own end.
                    let shown_drained = matches!(
                        &slot.state,
                        ActivityState::Running {
                            item: Some(ToolUse { tool_use_id: Some(t), .. }),
                        } if **t == **tuid
                    );
                    let delegation_over = matches!(
                        slot.state,
                        ActivityState::Running {
                            item: Some(ToolUse {
                                kind: ToolKind::Task,
                                ..
                            })
                        }
                    ) && (none_left || shown_drained);
                    if answered || delegation_over {
                        let ctx = self.settle_ctx(slot);
                        fsm::settle(slot, ctx, now);
                    }
                }
                true
            }
            _ => false,
        }
    }

    /// Fire deferred b1 cascades whose [`B1_CASCADE_GRACE`] elapsed (#151). The
    /// fire-time check IS the cancel mechanism: a due entry is discarded, not fired,
    /// while its parent has a Task in flight, shows an untracked Task or is
    /// `dispatching` one — no cancel-on-insert bookkeeping to drift from the ledger.
    fn fire_pending_b1_cascades(
        &mut self,
        scene: &mut SceneState,
        dispatching: Option<AgentId>,
        now: SystemTime,
    ) {
        let due: Vec<AgentId> = self
            .pending_b1_cascades
            .iter()
            .filter(|(_, armed)| elapsed_at_least(now, **armed, B1_CASCADE_GRACE))
            .map(|(id, _)| *id)
            .collect();
        let mut fired = Vec::with_capacity(due.len());
        for id in due {
            self.pending_b1_cascades.remove(&id);
            if self.corr.calls.any_task_in_flight(&id)
                || scene.agents.get(&id).is_some_and(shows_untracked_task)
                || dispatching == Some(id)
            {
                continue;
            }
            tracing::debug!(agent_id = ?id, "b1 grace elapsed — cascading completed subtree");
            fired.push(id);
        }
        scope::cascade_exit(scene, &fired, scope::StampSeed::No, now);
    }

    /// Mark agents as exiting once their [silence](Correlation::silence) outlasts
    /// their state-adaptive threshold. Uses `last_event_at` as the liveness
    /// signal, NOT `state_started_at`, which only tracks the current state's age.
    fn sweep_stale(&mut self, scene: &mut SceneState, now: SystemTime) {
        let agents = &scene.agents;
        let tree = scope::ScopeTree::of(agents);
        let silence = |slot: &AgentSlot| self.corr.silence(slot.last_event_at, now);
        // A subagent under a requires-action parent is blocked with it, not dead:
        // Claude Code reports the network host its sandboxed command asks for on
        // the session (https://code.claude.com/docs/en/hooks#permissionrequest).
        let under_requires_action = tree.descendants_of(requires_action);
        // A parent lives while a subagent waits or works inside its own window: one
        // that ended its turn over a background child may idle on a shorter one. An
        // idle subagent holds nobody, or a rename of it would keep a dead parent.
        let over_live = tree.ancestors_of(|slot| {
            !matches!(slot.state, ActivityState::Idle) && silence(slot) <= stale_threshold(slot)
        });
        // A vouched ancestor's DELEGATED subtree inherits it: the probe
        // never vouches subagent ids, and a parked parent reads Running.
        let under_vouched_delegation = tree.descendants_of(|a| {
            self.corr.vouch_fresh(&a.agent_id, now)
                && self.corr.calls.any_task_in_flight(&a.agent_id)
        });
        let stale: Vec<AgentId> = agents
            .values()
            .filter(|slot| slot.exiting_at.is_none())
            .filter_map(|slot| {
                let id = slot.agent_id;
                // No descendant exempts a requires-action node, so a requires-action
                // pair can't exempt each other (#238).
                if under_requires_action.contains(&id)
                    || (!requires_action(slot) && over_live.contains(&id))
                {
                    return None;
                }
                // Probe-vouched (#220): a recent ProofOfLife means the process
                // is alive RIGHT NOW, so event silence is not death.
                if self.corr.vouch_fresh(&id, now) || under_vouched_delegation.contains(&id) {
                    return None;
                }
                let age = silence(slot);
                let threshold = stale_threshold(slot);
                if age <= threshold {
                    return None;
                }
                tracing::info!(
                    agent_id = ?id,
                    label = ?&*slot.label,
                    age_secs = age.as_secs(),
                    threshold_secs = threshold.as_secs(),
                    "stale agent — marking exiting"
                );
                Some(id)
            })
            .collect();
        // Cascading keeps a stale-swept (or SessionEnd-less) parent from leaving orphans.
        scope::cascade_exit(scene, &stale, scope::StampSeed::Yes, now);
    }

    /// Retire the per-slot correlation a departing life owns, on BOTH a
    /// resurrect-in-place and a slot removal. Death-only teardown deliberately
    /// stays at the sweep site, [`Self::sweep_exited`]: it must NOT run on a
    /// resurrect.
    fn remove_agent_correlation(&mut self, id: &AgentId) {
        self.corr.action_requests.end_life(id);
        self.corr.turns.end_life(*id);
        self.corr.calls.end_life(id);
        self.pending_b1_cascades.remove(id);
    }

    /// Removing a parent does NOT null any surviving child's `parent_id` — that
    /// pointer is left dangling intentionally. The scope walks tolerate it via
    /// their `None => break` guards, and scanning every child on each parent
    /// removal would cost with no behavioral benefit.
    fn sweep_exited(&mut self, scene: &mut SceneState, now: SystemTime) {
        let expired: Vec<AgentId> = scene
            .agents
            .iter()
            .filter_map(|(id, slot)| slot.walked_out(now).then_some(*id))
            .collect();
        // Only a slot leaving frees a desk, and every apply sweeps.
        if expired.is_empty() {
            return;
        }
        for id in expired {
            scene.agents.remove(&id);
            // Runs on the apply path too, where `tick`'s `retain` doesn't.
            self.remove_agent_correlation(&id);
            // Evict with the slot, else a same-id ghost inherits the vouch.
            self.corr.recent_proof_of_life.remove(&id);
            // A resurrect keeps `tokens_used`, `tool_call_count` and `model`, so
            // it keeps the records behind them.
            self.corr.counted_readings.forget(&id);
            self.corr.calls.forget(&id);
            self.corr.model_set_by_info.remove(&id);
            self.corr.reading_holders.release(id, now);
            self.corr.call_holders.release(id, now);
            self.corr.note_removed(id, now);
        }
        // A desk it freed goes to the oldest unseated agent.
        scene.seat_unseated(|_| true, |_| Some(now));
    }
}

/// What a call or a reading is counted by: the id it has in its own agent's
/// transcript, and the copy id it keeps across its source's.
#[derive(Clone, Copy)]
struct WireIds<'a> {
    own: Option<&'a str>,
    copy: Option<&'a CopyId>,
}

fn requires_action(slot: &AgentSlot) -> bool {
    matches!(slot.state, ActivityState::RequiresAction { .. })
}

#[cfg(test)]
mod tests;
