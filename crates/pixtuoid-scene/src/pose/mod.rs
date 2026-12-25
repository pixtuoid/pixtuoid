//! Pose layer: re-exports the stateless pieces from the `pure` sibling and adds
//! the routed machinery — `derive_with_routing`, whose walks follow A*-routed
//! polylines and whose state transitions are smoothed with a snap-back walk
//! instead of teleporting back to the desk.

mod pure;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::SystemTime;

use pixtuoid_core::AgentId;
use pixtuoid_core::state::{ActivityState, AgentSlot};

use crate::physics::{WalkIntent, WalkProfile};
use crate::walk::{
    LegEnd, LegPlan, Lifted, OneShotLeg, Planner, WalkLeg, WalkState, WanderState, advance_wander,
};

pub(crate) use pure::Pose;
#[cfg(test)]
pub(crate) use pure::WANDER_WALK_EST_MS;
pub(crate) use pure::{
    ENTRY_ANIMATION_MS, STALE_RESUME_GAP_BASE_MS, WANDER_DWELL_EST_MS, arriving, dwell_ms,
    stale_resume_gap_ms,
};
pub use pure::{
    est_wander_cycle_ms, is_aimless_cycle, seated_dwell_ms, takes_trip, waypoint_index_for_cycle,
};
// These stay crate-internal: a `pub use` would try to widen their `pub(crate)`
// visibility.
pub(crate) use pure::{SpotClaims, resolve_wander_target, typing_frame, walk_frame};

use crate::layout::{HomeDesk, Point, SceneLayout, desk_walk_anchor_facing};
#[cfg(test)]
use crate::pathfind::Router;

/// What [`derive_with_routing`] plans walk legs with and records into.
#[derive(Debug)]
pub(crate) struct RouteCtx<'a> {
    /// What this frame plans walk legs with.
    pub planner: Planner<'a>,
    /// Per-agent walk state, keyed by `AgentId`.
    pub walks: &'a mut HashMap<AgentId, WalkState>,
    /// When the frame next changes by itself.
    pub next_change: &'a mut crate::sim::SelfChange,
}

/// Owns the stores a [`RouteCtx`] borrows, so a test threads one value.
#[cfg(test)]
pub(crate) struct RouteRig<R> {
    pub(crate) router: R,
    pub(crate) walks: HashMap<AgentId, WalkState>,
    pub(crate) motion: crate::anim::Motion,
    pub(crate) next_change: crate::sim::SelfChange,
}

#[cfg(test)]
impl<R: Router> RouteRig<R> {
    pub(crate) fn new(router: R) -> Self {
        Self {
            router,
            walks: HashMap::new(),
            motion: crate::anim::Motion::Full,
            next_change: crate::sim::SelfChange::default(),
        }
    }

    /// `id` last drawn at `at`, walking or at a waypoint.
    pub(crate) fn draw_at(&mut self, id: AgentId, at: Point) {
        self.walks.entry(id).or_default().drawn_at = Some(at);
    }

    pub(crate) fn drawn_at(&self, id: AgentId) -> Option<Point> {
        self.walks.get(&id)?.drawn_at
    }

    pub(crate) fn rctx(&mut self) -> RouteCtx<'_> {
        RouteCtx {
            planner: Planner {
                router: &self.router,
                motion: self.motion,
            },
            walks: &mut self.walks,
            next_change: &mut self.next_change,
        }
    }
}

/// A frame's draw of an agent.
#[derive(Debug, Clone)]
pub(crate) struct Drawn {
    pub(crate) pose: Pose,
    /// [`WalkState::drawn_at`].
    at: Option<Point>,
    /// [`WalkState::walk_path`].
    path: Option<Arc<[Point]>>,
}

impl Drawn {
    /// At its desk or in a pointer's hand, which [`WalkState::drawn_at`] leaves out.
    pub(crate) fn unrecorded(pose: Pose) -> Self {
        Self {
            pose,
            at: None,
            path: None,
        }
    }

    /// At its waypoint, seated or on its feet, drawn at `at`.
    pub(crate) fn at_waypoint(pose: Pose, at: Point) -> Self {
        Self {
            pose,
            at: Some(at),
            path: None,
        }
    }

    /// On `leg`, `elapsed_ms` into it.
    pub(crate) fn walking(leg: &WalkLeg, elapsed_ms: u64) -> Self {
        let segment = leg.segment(elapsed_ms);
        Self {
            pose: Pose::Walking { segment },
            at: Some(segment.at()),
            path: Some(Arc::clone(&leg.path)),
        }
    }
}

/// Snap-back ARM window (ms): only trigger a snap-back walk if the state flip
/// happened within this long. NOT a render cap — the armed walk runs
/// to completion by physics (`walk_arrived`).
const SNAP_BACK_MS: u64 = 900;
/// Minimum manhattan distance (px) from the current rendered position to the
/// desk before animating the snap-back; below this the teleport is invisible.
const SNAP_BACK_MIN_DIST: u16 = 8;
/// Safety margin (ms) shaved off `EXIT_GRACE_WINDOW` so the time-compressed exit
/// walk reaches the door before the reducer GCs the slot.
const EXIT_BUDGET_MARGIN_MS: u64 = 300;

/// The home desk's ARRIVAL target: a reachable cell on an ALLOWED side
/// (`DESK_APPROACH` = N/E/W, excluding the south front), so an arriving agent
/// walks AROUND to sit behind the desk instead of straight through its front.
/// The chair itself is blocked, so targeting it directly made A\* fall back to a
/// straight `door→chair` line THROUGH the desk body.
///
/// Scans from the CHAIR, not the desk's top-left origin: the footprint is
/// anchored top-left, so a corner scan is lopsided and can't clear the body to
/// the EAST — the east side would read as walled-off. `None` only in a
/// degenerate layout where every allowed side is walled off.
pub(crate) fn desk_approach_cell(desk: HomeDesk, layout: &SceneLayout) -> Option<Point> {
    use crate::layout::{Furniture, desk_walk_anchor_facing};
    // The desk's OWN facing, not a constant: `ApproachSides` is canonical (facing-South) and
    // rotated by it, so a back-turned desk is approached from its south front, not walled off there.
    let HomeDesk { at, facing } = desk;
    let chair = desk_walk_anchor_facing(at, facing, layout.inner);
    layout.approach_point(Furniture::Desk, chair, chair, facing)
}

/// The desk-side endpoint of a desk-bound walk leg, resolved the ONE unified way
/// so no leg can regress to aiming A\* at the blocked chair: aiming there makes
/// `find_path` snap to the NEAREST walkable cell — the south front for a
/// south-facing chair — so the agent arrives through the desk front.
///
/// The reachable N/E/W cell to hand A\*, and the chair beside it, or the chair on
/// its own in the degenerate boxed-in layout.
pub(crate) fn desk_leg_end(desk: HomeDesk, layout: &SceneLayout) -> LegEnd {
    let chair = desk_walk_anchor_facing(desk.at, desk.facing, layout.inner);
    match desk_approach_cell(desk, layout) {
        Some(cell) => LegEnd {
            cell,
            seat: Some(chair),
        },
        None => LegEnd::standing(chair),
    }
}

/// Where a cancelled walkout must re-enter FROM, or `None` when there was no
/// walkout to cancel.
enum ReEnter {
    /// The walkout ARRIVED — the sprite is off-floor, so the door is the only
    /// honest origin.
    Door,
    Live(Point),
}

/// Take a spent EXIT leg off the non-exiting path and say where entry re-arms.
///
/// An exit leg surviving onto this path means `exiting_at` was cleared under us
/// without re-stamping `arrived_at`, so the entry window can never re-arm the
/// entry branch on its own and the agent would pop onto its chair. The take is
/// load-bearing on its own: a retained arrived leg is replayed by the NEXT exit,
/// vanishing the sprite on its first frame instead of walking out.
fn take_cancelled_walkout(walk: &mut WalkState, now: SystemTime) -> Option<ReEnter> {
    let OneShotLeg { started_at, leg } = walk.exit.take()?;
    // Its way in now, so neither walk the walkout cut off resumes.
    walk.entry = None;
    walk.snap_back = None;
    let elapsed = crate::anim::elapsed_ms(now, started_at);
    Some(if leg.arrived(exit_elapsed_ms(&leg.profile, elapsed)) {
        ReEnter::Door
    } else {
        walk.drawn_at.map_or(ReEnter::Door, ReEnter::Live)
    })
}

/// Time-compressed elapsed for an EXIT leg, so the walk REACHES the door before
/// the reducer's `EXIT_GRACE_WINDOW` reaps the slot; without it the slot is GC'd
/// mid-walk and the sprite vanishes in the corridor. (Entry has no such cap —
/// nothing GCs an entering agent.)
///
/// `floor::recompute_door_anim_max_ms` asks "has the walkout finished?" too and
/// deliberately stays UNCOMPRESSED: it wants the physics window for a door
/// cosmetic, not the render's deadline.
fn exit_elapsed_ms(profile: &WalkProfile, elapsed_ms: u64) -> u64 {
    let budget = (pixtuoid_core::state::reducer::EXIT_GRACE_WINDOW.as_millis() as u64)
        .saturating_sub(EXIT_BUDGET_MARGIN_MS);
    if profile.total_ms() > budget {
        (elapsed_ms.saturating_mul(profile.duration_ms) / budget.max(1)).max(elapsed_ms)
    } else {
        elapsed_ms
    }
}

/// State → pose derivation: Walking poses trace an A*-routed polyline over the
/// layout mask corner-by-corner instead of cutting through obstacles.
///
/// Each leg is planned once, as it sets off, and later frames only ask that
/// [`WalkLeg`] where it is. [`WalkState::drawn_at`] is consulted on state
/// transitions so an agent whose pose flipped mid-wander walks back to the desk
/// instead of teleporting.
pub(crate) fn derive_with_routing(
    slot: &AgentSlot,
    now: SystemTime,
    layout: &SceneLayout,
    rctx: &mut RouteCtx<'_>,
) -> Option<Pose> {
    let drawn = routed_pose(slot, now, layout, rctx);
    if let Some(walk) = rctx.walks.get_mut(&slot.agent_id) {
        walk.walk_path = None;
        if let Some(Drawn { at, path, .. }) = &drawn {
            (walk.drawn_at, walk.walk_path) = (*at, path.clone());
        }
    }
    drawn.map(|d| d.pose)
}

/// [`derive_with_routing`]'s draw: every arm says where it stands, so none can
/// skip the record or its forgetting.
fn routed_pose(
    slot: &AgentSlot,
    now: SystemTime,
    layout: &SceneLayout,
    rctx: &mut RouteCtx<'_>,
) -> Option<Drawn> {
    let id = slot.agent_id;
    let desk = layout.home_desk_of(slot)?;
    let home = desk_leg_end(desk, layout);
    let door = LegEnd::standing(layout.door_threshold);
    let RouteCtx {
        planner,
        ref mut walks,
        ref mut next_change,
    } = *rctx;
    let walk = walks.entry(id).or_default();

    if let Some(exit_time) = slot.exiting_at {
        let armed = match walk.exit.take() {
            Some(armed) => armed,
            None => {
                // From wherever the agent actually is — otherwise one mid-coffee-run at
                // session end teleports to the desk before walking to the door.
                let from = match walk.lifted.take() {
                    Some(Lifted::Held(at) | Lifted::Dropped(at)) => {
                        LegEnd::standing(landing(at, home.cell, layout))
                    }
                    Some(Lifted::Home(_)) | None => {
                        walk.drawn_at.map_or(home, |at| departure(at, walk, home))
                    }
                };
                let plan = LegPlan {
                    from,
                    to: door,
                    intent: WalkIntent::Exit,
                };
                planner.one_shot(layout, id, exit_time, plan)
            }
        };
        let OneShotLeg { started_at, leg } = walk.exit.insert(armed);
        let elapsed_ms = crate::anim::elapsed_ms(now, *started_at);
        return leg_pose(leg, exit_elapsed_ms(&leg.profile, elapsed_ms));
    }

    let re_enter = take_cancelled_walkout(walk, now);

    // A pointer's hold, and the walk home after it, outrank all but the exit,
    // and stand in for the re-entry of a walkout they cancel.
    if let Some(drawn) = lifted_pose(id, now, layout, home, planner, walk) {
        return Some(drawn);
    }

    let entry_started = if re_enter.is_some() {
        Some(now)
    } else {
        arriving(slot, now)
    };
    if walk.entry.is_none()
        && let Some(started_at) = entry_started
    {
        let from = match re_enter {
            Some(ReEnter::Live(at)) => departure(at, walk, home),
            _ => door,
        };
        // A cancelled exit can leave the state's start as it was, and
        // `advance_wander` would then take the cut-short trip up again.
        walk.wander = WanderState::fresh();
        let plan = LegPlan {
            from,
            to: home,
            intent: WalkIntent::Entry,
        };
        walk.entry = Some(planner.one_shot(layout, id, started_at, plan));
    }
    if let Some(OneShotLeg { started_at, leg }) = &walk.entry
        && let Some(drawn) = leg_pose(leg, crate::anim::elapsed_ms(now, *started_at))
    {
        return Some(drawn);
    }

    // Before the state's own pose: one change of state sends an agent home, and
    // the next can come while it is still on its way.
    if let Some(drawn) = snap_back_pose(slot, now, layout, home, planner, walk) {
        return Some(drawn);
    }
    // At its desk and at work it drops its claim, else the frozen `wander.target`
    // holds that spot or place for the whole burst.
    if !matches!(slot.state, ActivityState::Idle) {
        walk.wander = WanderState::fresh();
    }

    Some(match slot.state {
        ActivityState::Running { .. } => Drawn::unrecorded(Pose::SeatedTyping),
        ActivityState::RequiresAction { .. } => Drawn::unrecorded(Pose::SeatedIdle),
        ActivityState::Idle => {
            let (drawn, turns_at) = advance_wander(slot, now, layout, desk, planner, walks);
            if let Some(at) = turns_at {
                next_change.at(at);
            }
            drawn
        }
    })
}

/// `slot`'s walk back to its chair, by its desk's [`LegEnd`] `home`, after its state
/// changed with it drawn away from there, since the state's own pose sits it down
/// at once; `None` once home.
fn snap_back_pose(
    slot: &AgentSlot,
    now: SystemTime,
    layout: &SceneLayout,
    home: LegEnd,
    planner: Planner<'_>,
    walk: &mut WalkState,
) -> Option<Drawn> {
    if walk.snap_back.is_none()
        && crate::anim::elapsed_ms(now, slot.state_started_at) < SNAP_BACK_MS
        && let Some(at) = walk.drawn_at
    {
        // To the CHAIR, not the desk origin: the chair is offset, so a
        // desk-origin gate re-fires forever once the agent settles on it.
        let chair = home.seat.unwrap_or(home.cell);
        let dist = at.x.abs_diff(chair.x) + at.y.abs_diff(chair.y);
        if dist >= SNAP_BACK_MIN_DIST {
            let plan = LegPlan {
                from: departure(at, walk, home),
                to: home,
                intent: WalkIntent::SnapBack,
            };
            let leg = planner.one_shot(layout, slot.agent_id, slot.state_started_at, plan);
            walk.snap_back = Some(leg);
        }
    }
    let OneShotLeg { started_at, leg } = walk.snap_back.as_ref()?;
    // PURE physics, no time-compression: `WalkIntent::SnapBack`'s higher
    // accel keeps the urgent return brisk on its own.
    let drawn = leg_pose(leg, crate::anim::elapsed_ms(now, *started_at));
    if drawn.is_none() {
        walk.snap_back = None;
    }
    drawn
}

/// Where the next leg of an agent last drawn at `at` starts, `home` its desk's
/// [`LegEnd`]: one on a seat, or partway onto or off it, leaves by the cell it sat down
/// from, where the router's own way could cross the seat's back.
fn departure(at: Point, walk: &WalkState, home: LegEnd) -> LegEnd {
    let within = |a: u16, b: u16, v: u16| (a.min(b)..=a.max(b)).contains(&v);
    [home, walk.wander.target.leg_end()]
        .into_iter()
        .find(|end| {
            end.seat.is_some_and(|seat| {
                within(end.cell.x, seat.x, at.x) && within(end.cell.y, seat.y, at.y)
            })
        })
        .map_or(LegEnd::standing(at), |end| LegEnd {
            cell: end.cell,
            seat: Some(at),
        })
}

/// The draw of a one-shot `leg`, `elapsed_ms` into it; `None` once it arrived.
fn leg_pose(leg: &WalkLeg, elapsed_ms: u64) -> Option<Drawn> {
    (!leg.arrived(elapsed_ms)).then(|| Drawn::walking(leg, elapsed_ms))
}

/// `id`'s draw while a pointer holds it, or on its walk home from where it was
/// set down, `home` its desk's [`LegEnd`]; `None` once home, or never lifted.
fn lifted_pose(
    id: AgentId,
    now: SystemTime,
    layout: &SceneLayout,
    home: LegEnd,
    planner: Planner<'_>,
    walk: &mut WalkState,
) -> Option<Drawn> {
    let walk_home = match walk.lifted.take()? {
        Lifted::Held(at) => {
            walk.lifted = Some(Lifted::Held(at));
            return Some(Drawn::unrecorded(Pose::Held { at }));
        }
        Lifted::Dropped(at) => {
            let plan = LegPlan {
                from: LegEnd::standing(landing(at, home.cell, layout)),
                to: home,
                intent: WalkIntent::SnapBack,
            };
            planner.one_shot(layout, id, now, plan)
        }
        Lifted::Home(leg) => leg,
    };
    let elapsed_ms = crate::anim::elapsed_ms(now, walk_home.started_at);
    let drawn = leg_pose(&walk_home.leg, elapsed_ms);
    if drawn.is_some() {
        walk.lifted = Some(Lifted::Home(walk_home));
    } else {
        // Its way in now, so the one it was lifted off never resumes.
        walk.entry = Some(walk_home);
        walk.snap_back = None;
    }
    drawn
}

/// Where an agent set down at `at` lands: on the nearest floor its legs
/// reach, else `home`.
fn landing(at: Point, home: Point, layout: &SceneLayout) -> Point {
    crate::pathfind::snap_point_where(&layout.walkable, at, |p| layout.reachable.reaches(p))
        .unwrap_or(home)
}

#[cfg(test)]
mod tests;
