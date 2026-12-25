//! Per-agent walk state owned by each `FloorCtx` in this crate.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use crate::physics::{
    Segment, WalkIntent, WalkProfile, octile_path_len, walk_arrived, walk_profile, walk_progress,
};
use pixtuoid_core::AgentId;
use pixtuoid_core::state::AgentSlot;

use crate::anim::Motion;
use crate::door::DoorWindow;
use crate::layout::{HomeDesk, Point, SceneLayout, WaypointKind};
use crate::pathfind::Router;
use crate::pose::desk_leg_end;
use crate::pose::{
    Drawn, Pose, SpotClaims, WANDER_DWELL_EST_MS, dwell_ms, est_wander_cycle_ms,
    resolve_wander_target, seated_dwell_ms, stale_resume_gap_ms, takes_trip,
};

/// Phase the wander cycle is currently in for a given agent.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum WanderPhase {
    /// Sitting at the desk between trips.
    Seated,
    /// Walking from desk to the chosen waypoint.
    WalkingOut(WalkLeg),
    /// Standing/sitting at the waypoint during the dwell beat.
    AtWaypoint,
    /// Walking from the waypoint back to the desk.
    WalkingBack(WalkLeg),
}

/// One walk, frozen as it is planned: the way it goes and how long that takes.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct WalkLeg {
    /// Times the whole of `path`.
    pub(crate) profile: WalkProfile,
    /// Where it turns, both ends included: the seat it rises off, the router's
    /// way, the seat it settles onto. Two points or more.
    pub(crate) path: Arc<[Point]>,
}

impl WalkLeg {
    /// Whether it is over `elapsed_ms` in, its arrival pause included.
    pub(crate) fn arrived(&self, elapsed_ms: u64) -> bool {
        walk_arrived(&self.profile, elapsed_ms)
    }

    /// The segment it is on `elapsed_ms` in, the end of the last once there.
    pub(crate) fn segment(&self, elapsed_ms: u64) -> Segment {
        let progress = walk_progress(&self.profile, elapsed_ms);
        match self.path[..] {
            [from, to] => Segment::straight(from, to, progress),
            _ => Segment::on_route(&self.path, progress),
        }
    }
}

/// A one-shot leg (entry / exit / snap-back / a pointer's walk home), under way.
#[derive(Debug, Clone)]
pub(crate) struct OneShotLeg {
    /// Wall-clock instant the leg armed.
    pub(crate) started_at: SystemTime,
    pub(crate) leg: WalkLeg,
}

/// A resolved wander destination: the walkable target cell plus WHAT it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct WanderTarget {
    /// Destination pixel of the current trip: an amble cell, a waypoint's approach,
    /// or a later visitor's place a step aside of a shared machine's.
    pub dest: Point,
    /// Whether `dest` is a named waypoint (with optional seat) or an aimless amble.
    pub kind: WanderKind,
}

impl WanderTarget {
    /// The trip's far end, for a leg out to it or back.
    pub(crate) fn leg_end(self) -> LegEnd {
        LegEnd {
            cell: self.dest,
            seat: self.kind.seat(),
        }
    }
}

/// What KIND of wander destination [`WanderTarget::dest`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WanderKind {
    /// A named lounge waypoint. `seat = Some(S)` ⇒ the walk SETTLES from the
    /// approach point `dest` onto `S` (and rises from `S` on the way back) so
    /// arrival/departure don't pop; `seat = None` ⇒ the agent stands AT `dest`.
    Named {
        /// Index into `layout.waypoints`.
        wp_idx: usize,
        /// Kind of the target waypoint.
        kind: WaypointKind,
        /// Seat foot cell to settle onto; `None` for a stand-at obstacle.
        seat: Option<Point>,
    },
    /// An aimless amble to a random walkable point (no named waypoint, no seat).
    Aimless,
}

impl WanderKind {
    pub(crate) fn seat(self) -> Option<Point> {
        match self {
            WanderKind::Named { seat, .. } => seat,
            WanderKind::Aimless => None,
        }
    }

    pub(crate) fn at_pose(self, dest: Point) -> crate::pose::Pose {
        match self {
            WanderKind::Named { wp_idx, kind, .. } => crate::pose::Pose::AtWaypoint {
                wp: wp_idx,
                kind,
                dest,
            },
            WanderKind::Aimless => crate::pose::Pose::AimlessAt { dest },
        }
    }
}

/// The elastic cyclic-wander timeline state machine for one agent (desk →
/// waypoint → desk, repeating). `advance_wander` transitions the fields as a
/// unit.
#[derive(Debug, Clone)]
pub struct WanderState {
    /// Wander cycle counter, incremented each time a cycle ends, seated or home
    /// from its trip (`sit_down`) — selects whether the cycle trips
    /// (`takes_trip`) and where to (`resolve_wander_target`).
    pub(crate) cycle_n: u64,
    /// Current phase of the wander cycle.
    pub(crate) phase: WanderPhase,
    /// Wall-clock instant the current phase began, reset every transition.
    /// Sentinel `UNIX_EPOCH` ⇒ a fresh agent `advance_wander` bootstraps.
    pub(crate) phase_started_at: SystemTime,
    /// The current trip's resolved destination. Set on each new `WalkingOut`;
    /// its `kind` resets to `Aimless` when a cycle completes.
    pub(crate) target: WanderTarget,
    /// Last `now` at which `advance_wander` performed a transition — idempotency:
    /// `now <= last_advanced_at` ⇒ a no-op on mutable state. Sentinel
    /// `UNIX_EPOCH` ⇒ never advanced.
    pub(crate) last_advanced_at: SystemTime,
}

/// Walk state for one live agent on one floor.
#[derive(Debug, Clone)]
pub struct WalkState {
    /// The arrival walk, snapshotted at door-crossing and again on a new layout
    /// ([`relaid`](Self::relaid)), or a pointer's walk home ([`Lifted::Home`])
    /// once that arrives. A resurrect that cancels an IN-FLIGHT walkout re-enters
    /// from wherever the sprite is.
    pub(crate) entry: Option<OneShotLeg>,
    /// The walkout, snapshotted when `exiting_at` fires and again on a new
    /// layout, from where a pointer's hold lands it, else where it was last
    /// drawn walking or at a waypoint (a new layout forgets that), else the desk
    /// anchor, so the exit doesn't teleport to the desk.
    pub(crate) exit: Option<OneShotLeg>,
    /// The snap-back: the walk to its chair of an agent whose state changed
    /// while it was out.
    pub(crate) snap_back: Option<OneShotLeg>,

    /// The elastic cyclic-wander timeline state machine. See [`WanderState`].
    pub(crate) wander: WanderState,

    /// Where its last frame drew it walking or at a waypoint, `None` for a draw
    /// elsewhere: a change of state or an exit walks it on from there, however
    /// long ago that was, instead of teleporting it.
    pub(crate) drawn_at: Option<Point>,

    /// The path of the leg this frame draws, `None` on a frame that isn't
    /// walking; the walkable debug layer draws it.
    pub(crate) walk_path: Option<Arc<[Point]>>,

    /// A coffee is in its hand: from the counter, or off its desk on its way
    /// out, until it next sits at its desk.
    pub(crate) coffee_in_hand: bool,

    /// Lifted by a pointer, and walking home after: overrides the wander and
    /// the state's pose until it arrives.
    pub(crate) lifted: Option<Lifted>,
}

/// An agent a pointer lifted.
#[derive(Debug, Clone)]
pub(crate) enum Lifted {
    /// In hand, its feet at this point.
    Held(Point),
    /// Set down here, until the next derivation arms the walk home from it.
    Dropped(Point),
    /// The walk home.
    Home(OneShotLeg),
}

impl Default for WalkState {
    fn default() -> Self {
        Self {
            entry: None,
            exit: None,
            snap_back: None,
            wander: WanderState::fresh(),
            drawn_at: None,
            walk_path: None,
            coffee_in_hand: false,
            lifted: None,
        }
    }
}

impl WalkState {
    /// While the elevator at `door` is open for the agent's walk through it.
    pub(crate) fn door_window(&self, door: Point) -> Option<DoorWindow> {
        match (&self.exit, &self.entry) {
            (Some(exit), _) => {
                let walk_ms = exit.leg.profile.total_ms();
                Some(DoorWindow::way_out(exit.started_at, walk_ms))
            }
            (None, Some(entry))
                if self.lifted.is_none() && entry.leg.path.first() == Some(&door) =>
            {
                let walk_ms = entry.leg.profile.total_ms();
                Some(DoorWindow::way_in(entry.started_at, walk_ms))
            }
            _ => None,
        }
    }

    /// The agent's wander timeline.
    #[doc(hidden)]
    pub fn wander(&self) -> &WanderState {
        &self.wander
    }

    /// Whether a pointer holds it.
    pub(crate) fn carried(&self) -> bool {
        matches!(self.lifted, Some(Lifted::Held(_)))
    }

    /// In a pointer's hand, its feet at `at`, which ends its trip.
    pub(crate) fn carry(&mut self, at: Point) {
        self.lifted = Some(Lifted::Held(at));
        self.wander = WanderState::fresh();
    }

    /// Set down at `at`, to walk home from there.
    pub(crate) fn set_down(&mut self, at: Point) {
        self.lifted = Some(Lifted::Dropped(at));
        // One lifted and set down between two steps was never carried.
        self.wander = WanderState::fresh();
    }

    /// Moves its coffee as `pose` has it: into its hand at the counter, and
    /// onto its desk as it sits there. `leaves_with_one` where it walks out with
    /// a coffee to its name. Whether it just fetched one.
    pub(crate) fn move_coffee(&mut self, pose: &Pose, leaves_with_one: bool) -> bool {
        let at_counter = matches!(
            pose,
            Pose::AtWaypoint {
                kind: WaypointKind::Pantry,
                ..
            }
        );
        let fetched = at_counter && !self.coffee_in_hand;
        self.coffee_in_hand = match pose {
            Pose::SeatedIdle | Pose::SeatedTyping => false,
            _ => self.coffee_in_hand || at_counter || leaves_with_one,
        };
        fetched
    }

    /// On a new layout: fresh, as a floor fitted there directly finds it, but
    /// for where a pointer holds or set it down, which is the pointer's, and the
    /// coffee in its hand, which nothing else says is off its desk.
    pub(crate) fn relaid(&mut self) {
        let lifted = self.lifted.take().filter(|l| !matches!(l, Lifted::Home(_)));
        *self = Self {
            lifted,
            coffee_in_hand: self.coffee_in_hand,
            ..Self::default()
        };
    }
}

impl WanderState {
    /// Seated, both instants at the sentinel [`advance_wander`] bootstraps from,
    /// so its clock starts once it next sits idle at its desk.
    pub(crate) fn fresh() -> Self {
        Self {
            cycle_n: 0,
            phase: WanderPhase::Seated,
            phase_started_at: SystemTime::UNIX_EPOCH,
            // Placeholder — replaced on first WalkingOut transition.
            target: WanderTarget {
                dest: Point { x: 0, y: 0 },
                kind: WanderKind::Aimless,
            },
            last_advanced_at: SystemTime::UNIX_EPOCH,
        }
    }

    /// When the current phase began.
    #[doc(hidden)]
    pub fn phase_started_at(&self) -> SystemTime {
        self.phase_started_at
    }

    /// The last `now` at which the timeline transitioned.
    #[doc(hidden)]
    pub fn last_advanced_at(&self) -> SystemTime {
        self.last_advanced_at
    }
}

/// Advance the wander state machine by one frame for the given idle agent, and
/// draw it; beside that, when a dwell's phase ends and its next leg sets off,
/// drawn as begun then, or `None` while a leg is walked and under a tier no leg
/// takes time.
///
/// Transitions run ONLY when `now > wander.last_advanced_at`; otherwise the pose
/// is computed from the existing phase WITHOUT mutating any wander field, so a
/// repeat call at the same `now` changes nothing.
///
/// On the first call for a fresh Idle slot, `cycle_n` is fast-forwarded by the
/// estimated cycle, so an agent Idle before the first render takes up its trip
/// sequence where its idle time puts it, not at cycle 0.
pub(crate) fn advance_wander(
    slot: &AgentSlot,
    now: SystemTime,
    layout: &SceneLayout,
    desk: HomeDesk,
    planner: Planner<'_>,
    walks: &mut HashMap<AgentId, WalkState>,
) -> (Drawn, Option<SystemTime>) {
    let id = slot.agent_id;
    // Claims must be snapshotted BEFORE this agent's `&mut` — the two borrows of
    // `walks` can't overlap.
    let claimed = spot_claims(walks, id);
    let walk = walks.entry(id).or_default();

    // A fresh WalkState's epoch `phase_started_at` is below any real
    // `state_started_at`; we also re-seed when the slot (re-)entered Idle after a
    // different state.
    let is_fresh = walk.wander.phase_started_at < slot.state_started_at;

    // Stale resume: advanced before, but more than a full wander cycle ago — its
    // floor was off-screen (only the current floor renders) or `now` was frozen
    // (pause). Treat it as fresh so the bootstrap below snaps it to the right
    // cycle analytically instead of the phase machine replaying the backlog one
    // transition per frame (the visible "fast-forward all the movement" bug).
    // Don't raise the trigger to "max dwell": on-screen, `advance_wander` runs
    // every frame even DURING a 40 s lounge dwell, so only an off-screen floor or
    // a pause can exceed it. `unwrap_or(false)` treats a backward clock step as
    // "not stale" rather than snapping every agent to Seated.
    let is_stale_resume = walk.wander.last_advanced_at != SystemTime::UNIX_EPOCH
        && now
            .duration_since(walk.wander.last_advanced_at)
            .map(|d| d.as_millis() as u64 > stale_resume_gap_ms(id))
            .unwrap_or(false);

    if is_fresh || is_stale_resume {
        let elapsed_idle = crate::anim::elapsed_ms(now, slot.state_started_at);
        // The estimated full cycle, NOT stale_resume_gap_ms.
        let cycle = est_wander_cycle_ms(id);

        // Fast-forward `cycle_n`, but ALWAYS (re)start the phase clock cleanly in
        // Seated at `now`. Anchoring mid-cycle (`now - partial_ms`) made the phase
        // machine rush through the partial cycle's already-expired legs one
        // transition per frame — a desk↔waypoint teleport.
        walk.wander.phase = WanderPhase::Seated;
        walk.wander.cycle_n = elapsed_idle / cycle;
        walk.wander.phase_started_at = now;
    }

    let may_transition = now > walk.wander.last_advanced_at;

    let elapsed_phase = crate::anim::elapsed_ms(now, walk.wander.phase_started_at);

    let seated_dur = seated_dwell_ms(id);
    let dwell_dur = |target: WanderTarget| match target.kind {
        WanderKind::Named { kind, .. } => dwell_ms(kind, id),
        WanderKind::Aimless => WANDER_DWELL_EST_MS,
    };

    // At most one transition a frame, and a leg that sets off is drawn at its start.
    let mut drawn_ms = elapsed_phase;
    if may_transition {
        match &walk.wander.phase {
            WanderPhase::Seated if elapsed_phase >= seated_dur => {
                // None sets off under Still, its clock still keeping time.
                if !planner.motion.motions_take_time()
                    || !takes_trip(id, walk.wander.cycle_n)
                    || layout.waypoints.is_empty()
                {
                    walk.wander.cycle_n += 1;
                } else {
                    let target =
                        resolve_wander_target(id, walk.wander.cycle_n, layout, desk, &claimed);
                    walk.wander.target = target;
                    walk.wander.phase = WanderPhase::WalkingOut(planner.leg(
                        layout,
                        id,
                        LegPlan {
                            from: desk_leg_end(desk, layout),
                            to: target.leg_end(),
                            intent: WalkIntent::WanderOut,
                        },
                    ));
                    drawn_ms = 0;
                }
                advance_phase_clock(walk, seated_dur);
            }
            WanderPhase::WalkingOut(leg) if leg.arrived(elapsed_phase) => {
                let walk_total = leg.profile.total_ms();
                walk.wander.phase = WanderPhase::AtWaypoint;
                advance_phase_clock(walk, walk_total);
            }
            WanderPhase::AtWaypoint if elapsed_phase >= dwell_dur(walk.wander.target) => {
                let dwell = dwell_dur(walk.wander.target);
                advance_phase_clock(walk, dwell);
                let back = planner.leg(
                    layout,
                    id,
                    LegPlan {
                        from: walk.wander.target.leg_end(),
                        to: desk_leg_end(desk, layout),
                        intent: WalkIntent::WanderBack,
                    },
                );
                drawn_ms = 0;
                if back.arrived(drawn_ms) {
                    sit_down(walk, 0);
                } else {
                    walk.wander.phase = WanderPhase::WalkingBack(back);
                }
            }
            WanderPhase::WalkingBack(leg) if leg.arrived(elapsed_phase) => {
                let walk_total = leg.profile.total_ms();
                sit_down(walk, walk_total);
            }
            _ => {}
        }
        walk.wander.last_advanced_at = now;
    }

    let target = walk.wander.target;
    let (drawn, dwell) = match &walk.wander.phase {
        WanderPhase::Seated => (Drawn::unrecorded(Pose::SeatedIdle), Some(seated_dur)),
        WanderPhase::WalkingOut(leg) | WanderPhase::WalkingBack(leg) => {
            (Drawn::walking(leg, drawn_ms), None)
        }
        WanderPhase::AtWaypoint => {
            // The RENDERED position, since a snap-back or an exit sets off from it:
            // `dest` popped a sitter to its approach cell as it rose.
            let at = target.kind.seat().unwrap_or(target.dest);
            let pose = target.kind.at_pose(target.dest);
            (Drawn::at_waypoint(pose, at), Some(dwell_dur(target)))
        }
    };
    let turns_at = dwell
        .filter(|_| planner.motion.motions_take_time())
        .map(|ms| walk.wander.phase_started_at + Duration::from_millis(ms));
    (drawn, turns_at)
}

/// Advance the phase clock from its CURRENT anchor — not from `now` — so the
/// next phase starts exactly when this one's wall-time budget elapsed.
fn advance_phase_clock(walk: &mut WalkState, walk_total: u64) {
    walk.wander.phase_started_at += Duration::from_millis(walk_total);
}

/// Home from a walk back that took `walk_total`: the cycle is done.
fn sit_down(walk: &mut WalkState, walk_total: u64) {
    // `target.dest` is deliberately left as-is: the Seated arm never reads it
    // and the next WalkingOut overwrites it.
    walk.wander.cycle_n += 1;
    walk.wander.target.kind = WanderKind::Aimless;
    walk.wander.phase = WanderPhase::Seated;
    advance_phase_clock(walk, walk_total);
}

/// What every OTHER agent on this floor out on a named trip claims. Read from the
/// live wander targets, so it must be built BEFORE the caller takes its own
/// `&mut WalkState`.
///
/// Gating on **phase ≠ Seated** (not on the kind) is the honest "is this agent
/// actually out" signal: the bootstrap / stale-resume path re-seats an agent
/// WITHOUT touching its target. One leaving the office keeps its target too, for
/// the seat it rises off, and claims nothing.
fn spot_claims(walks: &HashMap<AgentId, WalkState>, exclude: AgentId) -> SpotClaims {
    let mut claims = SpotClaims::default();
    for (id, walk) in walks {
        if *id == exclude || walk.exit.is_some() || matches!(walk.wander.phase, WanderPhase::Seated)
        {
            continue;
        }
        let WanderTarget { dest, kind } = walk.wander.target;
        if let WanderKind::Named { wp_idx, kind, .. } = kind {
            claims.claim(wp_idx, kind, dest);
        }
    }
    claims
}

/// One end of a walk leg.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LegEnd {
    /// The cell the router's way ends at.
    pub(crate) cell: Point,
    /// The seat beside it the leg rises off or settles onto, a short glide the
    /// router never plans: a seat's own cell may be blocked.
    pub(crate) seat: Option<Point>,
}

impl LegEnd {
    /// On its feet at `cell`.
    pub(crate) fn standing(cell: Point) -> Self {
        Self { cell, seat: None }
    }
}

/// One walk leg to plan.
#[derive(Debug, Clone, Copy)]
pub(crate) struct LegPlan {
    pub(crate) from: LegEnd,
    pub(crate) to: LegEnd,
    /// Why the agent walks this leg — picks the gait.
    pub(crate) intent: WalkIntent,
}

/// What a frame plans its walk legs with.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Planner<'a> {
    /// What routes a leg.
    pub(crate) router: &'a dyn Router,
    /// How much of the office moves.
    pub(crate) motion: Motion,
}

impl Planner<'_> {
    /// `profile` for a walk set off now: [`WalkProfile::INSTANT`] where none
    /// takes time ([`Motion::motions_take_time`]).
    pub(crate) fn timed(self, profile: WalkProfile) -> WalkProfile {
        if self.motion.motions_take_time() {
            profile
        } else {
            WalkProfile::INSTANT
        }
    }

    /// `id`'s walk on `plan`, set off now.
    pub(crate) fn leg(self, layout: &SceneLayout, id: AgentId, plan: LegPlan) -> WalkLeg {
        let LegPlan { from, to, intent } = plan;
        let aim = jitter_aim(id, to.cell);
        let mut path = self.router.route(layout, from.cell, to.cell, aim);
        if let Some(seat) = from.seat.filter(|seat| path.first() != Some(seat)) {
            path.insert(0, seat);
        }
        path.extend(to.seat.filter(|seat| path.last() != Some(seat)));
        // Measured with the seats on it: a leg timed short of its path reaches
        // its end before the figure does, which pops there.
        let profile = walk_profile(octile_path_len(&path).max(1), intent, id);
        WalkLeg {
            profile: self.timed(profile),
            path: path.into(),
        }
    }

    /// `id`'s one-shot walk on `plan`, armed at `started_at`.
    pub(crate) fn one_shot(
        self,
        layout: &SceneLayout,
        id: AgentId,
        started_at: SystemTime,
        plan: LegPlan,
    ) -> OneShotLeg {
        OneShotLeg {
            started_at,
            leg: self.leg(layout, id, plan),
        }
    }
}

/// Half-range (px) of the per-agent routing aim's jitter — the offset spans
/// `-JITTER_MAX_PX..=JITTER_MAX_PX`, so the modulus span is `2*MAX+1`.
const JITTER_MAX_PX: i32 = 4;
const JITTER_SPAN: u64 = (2 * JITTER_MAX_PX + 1) as u64;

/// Per-agent routing aim, hashed from the agent_id, so converging agents take
/// visibly different polylines (breaks the "ant trail").
fn jitter_aim(id: AgentId, p: Point) -> Point {
    const Y_HASH_SHIFT: u32 = 16;
    let h = id.raw();
    let jx = ((h % JITTER_SPAN) as i32 - JITTER_MAX_PX) as i16;
    let jy = (((h >> Y_HASH_SHIFT) % JITTER_SPAN) as i32 - JITTER_MAX_PX) as i16;
    Point {
        x: p.x.saturating_add_signed(jx),
        y: p.y.saturating_add_signed(jy),
    }
}

#[cfg(test)]
mod tests;
