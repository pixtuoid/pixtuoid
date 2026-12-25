//! Pose layer: re-exports the stateless pieces from the `pure` sibling and adds
//! the routed machinery — `PoseHistory` plus
//! `derive_with_routing`, which consults a `&mut dyn Router` so walking poses
//! follow A*-routed polylines and state transitions are smoothed with a
//! snap-back walk instead of teleporting back to the desk.

mod pure;

use std::collections::HashMap;
use std::time::SystemTime;

use pixtuoid_core::AgentId;
use pixtuoid_core::state::{ActivityState, AgentSlot};

use crate::physics::{Segment, WalkIntent, WalkProfile, walk_arrived, walk_progress};
use crate::walk::{
    LegPlan, Lifted, Planner, Settle, WalkLeg, WalkState, WanderKind, WanderPhase, advance_wander,
};
use crate::walkable::WalkableMask;

pub(crate) use pure::{
    ENTRY_ANIMATION_MS, STALE_RESUME_GAP_BASE_MS, WANDER_DWELL_EST_MS, arriving, dwell_ms,
    stale_resume_gap_ms,
};
pub(crate) use pure::{LegPose, Pose};
#[cfg(test)]
pub(crate) use pure::{WANDER_WALK_EST_MS, aimless_wander_seed, pick_aimless_dest};
pub use pure::{
    est_wander_cycle_ms, is_aimless_cycle, seated_dwell_ms, takes_trip, waypoint_index_for_cycle,
};
// These stay crate-internal: a `pub use` would try to widen their `pub(crate)`
// visibility.
pub(crate) use pure::{SpotClaims, resolve_wander_target, typing_frame, walk_frame};

use crate::layout::{HomeDesk, Point, SceneLayout, desk_walk_anchor_facing};
use crate::pathfind::Router;

/// The per-frame routing engine state threaded through pose derivation,
/// character anchoring, hit-testing and label placement. `now`/`layout` stay
/// separate args — frame inputs, not engine state.
#[derive(Debug)]
pub(crate) struct RouteCtx<'a> {
    /// What this frame plans walk legs with.
    pub planner: Planner<'a>,
    /// Per-agent rendered-position cache.
    pub history: &'a mut PoseHistory,
    /// Per-agent walk state, keyed by `AgentId`.
    pub walks: &'a mut HashMap<AgentId, WalkState>,
    /// When the frame next changes by itself.
    pub next_change: &'a mut crate::sim::SelfChange,
}

/// Owns the stores a [`RouteCtx`] borrows, so a test threads one value.
#[cfg(test)]
pub(crate) struct RouteRig<R> {
    pub(crate) router: R,
    pub(crate) history: PoseHistory,
    pub(crate) walks: HashMap<AgentId, WalkState>,
    pub(crate) motion: crate::anim::Motion,
    pub(crate) next_change: crate::sim::SelfChange,
}

#[cfg(test)]
impl<R: Router> RouteRig<R> {
    pub(crate) fn new(router: R) -> Self {
        Self {
            router,
            history: PoseHistory::new(),
            walks: HashMap::new(),
            motion: crate::anim::Motion::Full,
            next_change: crate::sim::SelfChange::default(),
        }
    }

    pub(crate) fn rctx(&mut self) -> RouteCtx<'_> {
        RouteCtx {
            planner: Planner {
                router: &mut self.router,
                motion: self.motion,
            },
            history: &mut self.history,
            walks: &mut self.walks,
            next_change: &mut self.next_change,
        }
    }
}

/// Where each agent was last drawn walking or at a waypoint, consulted on state
/// transitions and exits so an agent the viewer last saw away from its desk
/// walks on from there, however long ago that was, instead of teleporting.
#[derive(Debug, Default, Clone)]
pub struct PoseHistory {
    last: std::collections::HashMap<AgentId, Point>,
}

impl PoseHistory {
    /// A new, empty history.
    pub(crate) fn new() -> Self {
        Self::default()
    }
    /// This frame's draw of `agent_id`: where it stands walking or at a
    /// waypoint, or `None` for a draw elsewhere, which forgets it.
    pub(crate) fn set(&mut self, agent_id: AgentId, drawn_at: Option<Point>) {
        match drawn_at {
            Some(at) => self.last.insert(agent_id, at),
            None => self.last.remove(&agent_id),
        };
    }
    /// Drop entries for agents no longer in `scene`. Without this, every AgentId
    /// ever rendered leaks an entry for the process lifetime, per floor.
    pub(crate) fn evict_missing(&mut self, scene: &pixtuoid_core::state::SceneState) {
        self.last.retain(|id, _| scene.agents.contains_key(id));
    }
    /// Whether an entry exists for `agent_id`.
    pub fn contains(&self, agent_id: AgentId) -> bool {
        self.last.contains_key(&agent_id)
    }
    /// Where `agent_id` was last drawn walking or at a waypoint; a draw
    /// elsewhere forgets it.
    pub(crate) fn last_drawn(&self, agent_id: AgentId) -> Option<Point> {
        self.last.get(&agent_id).copied()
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
/// Returns `(routing_endpoint, chair_settle)`: the reachable N/E/W cell to hand
/// A\*, plus `Some(chair)` to prepend/append via [`Settle`] (the short glide
/// on/off the seat the router never plans), or `None` in the degenerate boxed-in
/// layout where the leg reverts to the direct chair target.
pub(crate) fn desk_leg_endpoint(desk: HomeDesk, layout: &SceneLayout) -> (Point, Option<Point>) {
    let chair = crate::layout::desk_walk_anchor_facing(desk.at, desk.facing, layout.inner);
    match desk_approach_cell(desk, layout) {
        Some(approach) => (approach, Some(chair)),
        None => (chair, None),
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
fn take_cancelled_walkout(
    walk: Option<&mut WalkState>,
    now: SystemTime,
    live: Option<Point>,
) -> Option<ReEnter> {
    let walk = walk?;
    let leg = walk.exit.take()?;
    // Its way in now, so neither walk the walkout cut off resumes.
    walk.entry = None;
    walk.snap_back = None;
    let elapsed = crate::anim::elapsed_ms(now, leg.started_at);
    Some(
        if walk_arrived(&leg.profile, exit_elapsed_ms(&leg.profile, elapsed)) {
            ReEnter::Door
        } else {
            live.map_or(ReEnter::Door, ReEnter::Live)
        },
    )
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
    if profile.duration_ms.saturating_add(profile.pause_ms) > budget {
        (elapsed_ms.saturating_mul(profile.duration_ms) / budget.max(1)).max(elapsed_ms)
    } else {
        elapsed_ms
    }
}

/// State → pose derivation: Walking poses trace an A*-routed polyline over the
/// layout mask corner-by-corner instead of cutting through obstacles.
///
/// [`RouteCtx::walks`] drives entry/exit physics — the A* path length is
/// snapshotted into a `WalkProfile` on first sighting (commit-to-route), and
/// later frames compute progress against that frozen profile.
/// [`RouteCtx::history`] is consulted on state transitions so an agent whose
/// pose flipped mid-wander walks back to the desk instead of teleporting.
pub(crate) fn derive_with_routing(
    slot: &AgentSlot,
    now: SystemTime,
    layout: &SceneLayout,
    rctx: &mut RouteCtx<'_>,
) -> Option<Pose> {
    // Only `route_walking_pose` records a route, so a frame that isn't walking
    // leaves none for the walkable debug layer to draw.
    if let Some(walk) = rctx.walks.get_mut(&slot.agent_id) {
        walk.walk_path = None;
    }
    let (pose, drawn_at) = routed_pose(slot, now, layout, rctx)?;
    rctx.history.set(slot.agent_id, drawn_at);
    Some(pose)
}

/// [`derive_with_routing`]'s pose, and where it stands when that is walking or
/// at a waypoint: every arm says, so no draw can skip the record or its
/// forgetting.
fn routed_pose(
    slot: &AgentSlot,
    now: SystemTime,
    layout: &SceneLayout,
    rctx: &mut RouteCtx<'_>,
) -> Option<(Pose, Option<Point>)> {
    let desk = layout.home_desk_of(slot)?;
    let (approach, chair_settle) = desk_leg_endpoint(desk, layout);
    let door = layout.door_threshold;

    if let Some(exit_time) = slot.exiting_at {
        let walk = rctx.walks.entry(slot.agent_id).or_default();
        let leg = match walk.exit {
            Some(leg) => leg,
            None => {
                // From wherever the agent actually is — otherwise one mid-coffee-run at
                // session end teleports to the desk before walking to the door.
                let (from, rise) = match walk.lifted.take() {
                    Some(Lifted::Held(at) | Lifted::Dropped(at)) => {
                        (landing(at, approach, layout), None)
                    }
                    Some(Lifted::Home(_)) | None => match rctx.history.last_drawn(slot.agent_id) {
                        Some(at) => departure(at, walk, (approach, chair_settle)),
                        None => (approach, chair_settle),
                    },
                };
                *walk.exit.insert(WalkLeg::set_off(
                    &mut rctx.planner,
                    &layout.walkable,
                    slot.agent_id,
                    exit_time,
                    LegPlan {
                        from,
                        to: door,
                        settle: Settle::from_pair(rise, None),
                        intent: WalkIntent::Exit,
                    },
                ))
            }
        };
        let elapsed_ms = crate::anim::elapsed_ms(now, leg.started_at);
        let elapsed_ms = exit_elapsed_ms(&leg.profile, elapsed_ms);
        return leg_pose(slot, layout, rctx, leg, elapsed_ms);
    }

    let live_now = rctx.history.last_drawn(slot.agent_id);
    let re_enter = take_cancelled_walkout(rctx.walks.get_mut(&slot.agent_id), now, live_now);

    // A pointer's hold, and the walk home after it, outrank all but the exit,
    // and stand in for the re-entry of a walkout they cancel.
    if let Some(pose) = lifted_pose(slot, now, layout, desk, rctx) {
        return Some(pose);
    }

    let walk = rctx.walks.entry(slot.agent_id).or_default();
    let entry_started = if re_enter.is_some() {
        Some(now)
    } else {
        arriving(slot, now)
    };
    if walk.entry.is_none()
        && let Some(started_at) = entry_started
    {
        let (from, rise) = match re_enter {
            Some(ReEnter::Live(at)) => departure(at, walk, (approach, chair_settle)),
            _ => (door, None),
        };
        walk.entry = Some(WalkLeg::set_off(
            &mut rctx.planner,
            &layout.walkable,
            slot.agent_id,
            started_at,
            LegPlan {
                from,
                to: approach,
                settle: Settle::from_pair(rise, chair_settle),
                intent: WalkIntent::Entry,
            },
        ));
    }
    if let Some(leg) = walk.entry {
        let elapsed_ms = crate::anim::elapsed_ms(now, leg.started_at);
        if let Some(pose) = leg_pose(slot, layout, rctx, leg, elapsed_ms) {
            return Some(pose);
        }
    }

    // Before the state's own pose: one change of state sends an agent home, and
    // the next can come while it is still on its way.
    if let Some(pose) = snap_back_pose(slot, now, layout, desk, rctx) {
        return Some(pose);
    }
    // At its desk and at work it drops its claim, else the frozen `wander.target`
    // holds that spot or place for the whole burst.
    if !matches!(slot.state, ActivityState::Idle)
        && let Some(walk) = rctx.walks.get_mut(&slot.agent_id)
    {
        walk.wander.target.kind = WanderKind::Aimless;
    }

    Some(match slot.state {
        ActivityState::Running { .. } => (Pose::SeatedTyping, None),
        ActivityState::RequiresAction { .. } => (Pose::SeatedIdle, None),
        ActivityState::Idle => {
            // A per-frame snapshot, so the arms below never re-borrow `rctx.walks`.
            let wf = advance_wander(slot, now, layout, desk, &mut rctx.planner, rctx.walks);
            if let Some(at) = wf.turns_at {
                rctx.next_change.at(at);
            }

            match wf.phase {
                WanderPhase::WalkingOut(_) => {
                    let dest = wf.dest;
                    let seat = wf.kind.seat();
                    let settle = Settle::from_pair(chair_settle, seat);
                    route_walking_pose(
                        slot,
                        layout,
                        rctx,
                        LegPose {
                            from: approach,
                            to: dest,
                            progress: wf.progress,
                            carrying_coffee: false,
                        },
                        settle,
                    )
                }
                WanderPhase::AtWaypoint(_) => {
                    let pose = wf.kind.at_pose(wf.dest);
                    // The RENDERED position, which snap-back/exit read as their origin:
                    // the seat cell for a seat waypoint, else `dest`. Recording `dest`
                    // popped the sprite to the off-side approach cell on frame one.
                    (pose, Some(wf.kind.seat().unwrap_or(wf.dest)))
                }
                WanderPhase::WalkingBack(_) => {
                    let carrying_coffee = wf.kind.carries_coffee();
                    let seat = wf.kind.seat();
                    let settle = Settle::from_pair(seat, chair_settle);
                    route_walking_pose(
                        slot,
                        layout,
                        rctx,
                        LegPose {
                            from: wf.dest,
                            to: approach,
                            progress: wf.progress,
                            carrying_coffee,
                        },
                        settle,
                    )
                }
                WanderPhase::Seated => (Pose::SeatedIdle, None),
            }
        }
    })
}

/// `slot`'s walk back to its chair after its state changed with it drawn away
/// from there, since the state's own pose sits it down at once; `None` once home.
fn snap_back_pose(
    slot: &AgentSlot,
    now: SystemTime,
    layout: &SceneLayout,
    desk: HomeDesk,
    rctx: &mut RouteCtx<'_>,
) -> Option<(Pose, Option<Point>)> {
    let walk = rctx.walks.entry(slot.agent_id).or_default();
    if walk.snap_back.is_none()
        && crate::anim::elapsed_ms(now, slot.state_started_at) < SNAP_BACK_MS
        && let Some(at) = rctx.history.last_drawn(slot.agent_id)
    {
        // To the CHAIR, not the desk origin: the chair is offset, so a
        // desk-origin gate re-fires forever once the agent settles on it.
        let chair = desk_walk_anchor_facing(desk.at, desk.facing, layout.inner);
        let dist = at.x.abs_diff(chair.x) + at.y.abs_diff(chair.y);
        if dist >= SNAP_BACK_MIN_DIST {
            let home = desk_leg_endpoint(desk, layout);
            let (from, rise) = departure(at, walk, home);
            walk.snap_back = Some(WalkLeg::set_off(
                &mut rctx.planner,
                &layout.walkable,
                slot.agent_id,
                slot.state_started_at,
                LegPlan {
                    from,
                    to: home.0,
                    settle: Settle::from_pair(rise, home.1),
                    intent: WalkIntent::SnapBack,
                },
            ));
        }
    }
    let leg = walk.snap_back?;
    // PURE physics, no time-compression: `WalkIntent::SnapBack`'s higher
    // accel keeps the urgent return brisk on its own.
    let elapsed_ms = crate::anim::elapsed_ms(now, leg.started_at);
    let pose = leg_pose(slot, layout, rctx, leg, elapsed_ms);
    if pose.is_none()
        && let Some(walk) = rctx.walks.get_mut(&slot.agent_id)
    {
        walk.snap_back = None;
    }
    pose
}

/// Where the next leg of an agent last drawn at `at` starts, and what it rises
/// off first: one on a seat, or partway onto or off it, leaves by the cell it
/// sat down from, where the router's own way could cross the seat's back.
/// `home` is its desk's [`desk_leg_endpoint`].
fn departure(at: Point, walk: &WalkState, home: (Point, Option<Point>)) -> (Point, Option<Point>) {
    let within = |a: u16, b: u16, v: u16| (a.min(b)..=a.max(b)).contains(&v);
    let trip = walk.wander.target;
    [home, (trip.dest, trip.kind.seat())]
        .into_iter()
        .find(|&(cell, seat)| {
            seat.is_some_and(|seat| within(cell.x, seat.x, at.x) && within(cell.y, seat.y, at.y))
        })
        .map_or((at, None), |(cell, _)| (cell, Some(at)))
}

/// `slot` on its one-shot `leg`, `elapsed_ms` into it; `None` once it arrived.
fn leg_pose(
    slot: &AgentSlot,
    layout: &SceneLayout,
    rctx: &mut RouteCtx<'_>,
    leg: WalkLeg,
    elapsed_ms: u64,
) -> Option<(Pose, Option<Point>)> {
    if walk_arrived(&leg.profile, elapsed_ms) {
        return None;
    }
    let LegPlan {
        from, to, settle, ..
    } = leg.plan;
    // Off a trip cut short on its way back, what it fetched is still in hand.
    let carrying_coffee = rctx.walks.get(&slot.agent_id).is_some_and(|walk| {
        matches!(walk.wander.phase, WanderPhase::WalkingBack(_))
            && walk.wander.target.kind.carries_coffee()
    });
    let pose = LegPose {
        from,
        to,
        progress: walk_progress(&leg.profile, elapsed_ms),
        carrying_coffee,
    };
    Some(route_walking_pose(slot, layout, rctx, pose, settle))
}

/// `slot`'s pose while a pointer holds it, or on its walk home from where it
/// was set down, `desk` its desk; `None` once home, or never lifted. Home, its
/// wander restarts seated from `now`, so the timeline it missed cannot teleport it.
fn lifted_pose(
    slot: &AgentSlot,
    now: SystemTime,
    layout: &SceneLayout,
    desk: HomeDesk,
    rctx: &mut RouteCtx<'_>,
) -> Option<(Pose, Option<Point>)> {
    let (home, chair_settle) = desk_leg_endpoint(desk, layout);
    let walk = rctx.walks.get_mut(&slot.agent_id)?;
    let leg = match walk.lifted? {
        Lifted::Held(at) => return Some((Pose::Held { at }, None)),
        Lifted::Dropped(at) => {
            let leg = WalkLeg::set_off(
                &mut rctx.planner,
                &layout.walkable,
                slot.agent_id,
                now,
                LegPlan {
                    from: landing(at, home, layout),
                    to: home,
                    settle: Settle::from_pair(None, chair_settle),
                    intent: WalkIntent::SnapBack,
                },
            );
            walk.lifted = Some(Lifted::Home(leg));
            leg
        }
        Lifted::Home(leg) => leg,
    };
    let elapsed_ms = crate::anim::elapsed_ms(now, leg.started_at);
    let pose = leg_pose(slot, layout, rctx, leg, elapsed_ms);
    if pose.is_none()
        && let Some(walk) = rctx.walks.get_mut(&slot.agent_id)
    {
        walk.lifted = None;
        // Its way in now, so the one it was lifted off never resumes.
        walk.entry = Some(leg);
        walk.snap_back = None;
        walk.wander.phase = WanderPhase::Seated;
        walk.wander.phase_started_at = now;
        walk.wander.last_advanced_at = now;
    }
    pose
}

/// Where an agent set down at `at` lands: on the nearest floor its legs
/// reach, else `home`.
fn landing(at: Point, home: Point, layout: &SceneLayout) -> Point {
    crate::pathfind::snap_point_where(&layout.walkable, at, |p| layout.reachable.reaches(p))
        .unwrap_or(home)
}

fn route_walking_pose(
    slot: &AgentSlot,
    layout: &SceneLayout,
    rctx: &mut RouteCtx<'_>,
    leg: LegPose,
    settle: Settle,
) -> (Pose, Option<Point>) {
    let router = &mut *rctx.planner.router;
    let walks = &mut *rctx.walks;
    let LegPose {
        from,
        to,
        progress,
        carrying_coffee,
    } = leg;

    let mut path = route_jittered(router, &layout.walkable, slot.agent_id, from, to);
    match settle {
        Settle::End(s) if path.last() != Some(&s) => path.push(s),
        Settle::Start(s) if path.first() != Some(&s) => path.insert(0, s),
        Settle::Both { start, end } => {
            // Append the end first so the prepend can't shift it.
            if path.last() != Some(&end) {
                path.push(end);
            }
            if path.first() != Some(&start) {
                path.insert(0, start);
            }
        }
        _ => {}
    }
    let segment = if path.len() <= 2 {
        Segment::straight(from, to, progress)
    } else {
        Segment::on_route(&path, progress)
    };
    walks.entry(slot.agent_id).or_default().walk_path = Some(path);
    let at = segment.at();
    (
        Pose::Walking {
            segment,
            carrying_coffee,
        },
        Some(at),
    )
}

/// Half-range (px) of the per-agent routing aim's jitter — the offset spans
/// `-JITTER_MAX_PX..=JITTER_MAX_PX`, so the modulus span is `2*MAX+1`.
const JITTER_MAX_PX: i32 = 4;
const JITTER_SPAN: u64 = (2 * JITTER_MAX_PX + 1) as u64;

/// Per-agent routing aim, hashed from the agent_id, so converging agents take
/// visibly different polylines (breaks the "ant trail"). Output must stay
/// bit-identical across every call site — a site aiming at the RAW goal
/// measures a differently-shaped polyline than the one rendered AND mints a
/// second router-cache key per leg.
pub(crate) fn jitter_aim(id: AgentId, p: Point) -> Point {
    const Y_HASH_SHIFT: u32 = 16;
    let h = id.raw();
    let jx = ((h % JITTER_SPAN) as i32 - JITTER_MAX_PX) as i16;
    let jy = (((h >> Y_HASH_SHIFT) % JITTER_SPAN) as i32 - JITTER_MAX_PX) as i16;
    Point {
        x: p.x.saturating_add_signed(jx),
        y: p.y.saturating_add_signed(jy),
    }
}

/// Route `from → to` aimed at the per-agent JITTERED goal. EVERY walk leg routes
/// through here, so the rendered shape, the measured profile length and the
/// router-cache key can't diverge (the [`jitter_aim`] lockstep contract).
pub(crate) fn route_jittered(
    router: &mut dyn Router,
    mask: &WalkableMask,
    id: AgentId,
    from: Point,
    to: Point,
) -> Vec<Point> {
    router.route(mask, from, to, jitter_aim(id, to))
}

#[cfg(test)]
mod tests;
