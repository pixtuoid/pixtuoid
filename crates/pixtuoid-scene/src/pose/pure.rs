//! The pose layer's stateless half: functions of the snapshot inputs only — no
//! routing, no per-frame history. The routed `derive_with_routing` in the sibling
//! `pose/mod.rs` composes them against each agent's `WalkState`.

use std::num::NonZeroU16;
use std::time::SystemTime;

use crate::layout::{
    Bounds, CHARACTER_SPRITE_H, CHARACTER_SPRITE_W, DwellWindow, HomeDesk, Pivot, Point,
    SceneLayout, Size, WaypointKind, desk_furniture_def, desk_walk_anchor_facing, furniture_def,
    upright_top_left,
};
use crate::sim::anchors::inside_insets;
use crate::sprite::Sprite;
use crate::walk::{WanderKind, WanderTarget};
use pixtuoid_core::AgentId;
use pixtuoid_core::state::AgentSlot;

/// Base of the stale-resume / off-screen-gap sentinel in
/// `walk::advance_wander` — above on-screen frame cadence, below a
/// floor-switch-away gap. NOT the wander dwell; see `dwell_ms` for that.
pub(crate) const STALE_RESUME_GAP_BASE_MS: u64 = 7_000;
/// Maximum extra time added per agent — jitter range is `[0, RANGE)`.
pub(crate) const STALE_RESUME_GAP_RANGE_MS: u64 = 6_000;

/// Stateless estimate of one wander walk leg: the real leg is physics-timed on
/// its route, which `est_wander_cycle_ms` can't run.
pub(crate) const WANDER_WALK_EST_MS: u64 = 3_500;
/// Companion estimate: the at-waypoint dwell beat (paired with `WANDER_WALK_EST_MS`).
pub(crate) const WANDER_DWELL_EST_MS: u64 = 18_000;

/// The frame of typing loop `anim` for `slot` on `beat`: the art's own loop,
/// phased by when it began typing so neighbours key out of step; the first
/// frame at rest.
pub(crate) fn typing_frame(slot: &AgentSlot, beat: crate::anim::Beat, anim: &Sprite) -> usize {
    if beat.is_rest() {
        return 0;
    }
    let frames = anim.frames().len();
    let phase = crate::anim::epoch_ms(slot.state_started_at) / u64::from(anim.frame_ms().max(1));
    let phase = (phase % frames as u64) as usize;
    (crate::pack::looping_frame_index(anim, beat) + phase) % frames
}

/// The frame walk `anim` shows [`travelled`](crate::physics::Segment::travelled) along
/// its leg: a full cycle each `stride`.
pub(crate) fn walk_frame(travelled: u32, anim: &Sprite, stride: NonZeroU16) -> usize {
    let frames = anim.frames().len() as u64;
    let per_cycle = u64::from(stride.get()) * u64::from(crate::physics::OCTILE_STRAIGHT_COST);
    ((u64::from(travelled) * frames / per_cycle) % frames) as usize
}

/// The entry window: the *upper bound* on how long after its arrival the
/// routed walk layer (`pose::derive_with_routing`) will attempt an entry walk.
/// NOT the walk duration — the walk completes when `physics::walk_arrived`
/// returns true.
pub(crate) const ENTRY_ANIMATION_MS: u64 = 4000;

/// `slot`'s arrival, while `now` is inside its entry window.
pub(crate) fn arriving(slot: &AgentSlot, now: SystemTime) -> Option<SystemTime> {
    (slot.arrived_at).filter(|&at| crate::anim::elapsed_ms(now, at) < ENTRY_ANIMATION_MS)
}

/// Per-agent stale-resume gap (ms): above this `now - last_advanced_at`,
/// `walk::advance_wander` treats the floor as off-screen/paused and
/// re-bootstraps analytically instead of replaying the backlog one transition
/// per frame. Jittered per agent so floors don't re-bootstrap in lockstep.
pub(crate) fn stale_resume_gap_ms(agent_id: AgentId) -> u64 {
    STALE_RESUME_GAP_BASE_MS + (agent_id.raw() >> 16) % STALE_RESUME_GAP_RANGE_MS
}

/// ⌊2⁶⁴/φ₃⌋, φ₃ the real root of x⁴ = x + 1.
const PHI3_GAMMA: u64 = 0xd1b5_4a32_d192_ed03;

/// Base dwell plus deterministic per-agent jitter within `window`. `tag` is NOT
/// a cryptographic salt — it decorrelates the callers' jitter from each other
/// and from the id-bit-slicing knobs (`speed_mult` / `pause_ms` / `cycle_ms`).
fn jittered_dwell(window: DwellWindow, agent_id: AgentId, tag: u64) -> u64 {
    let DwellWindow { base_ms, range_ms } = window;
    base_ms + pixtuoid_core::id::splitmix64(agent_id.raw() ^ tag) % range_ms.max(1)
}

/// Absolute dwell (ms) an agent lingers at a waypoint, per spot kind, with
/// per-agent jitter. A sofa / meeting seat is a long lounge; a vending grab
/// is quick.
pub(crate) fn dwell_ms(kind: WaypointKind, agent_id: AgentId) -> u64 {
    jittered_dwell(furniture_def(kind.furniture()).dwell, agent_id, PHI3_GAMMA)
}

/// Absolute dwell (ms) an agent sits at its desk between wander trips.
pub fn seated_dwell_ms(agent_id: AgentId) -> u64 {
    jittered_dwell(desk_furniture_def().dwell, agent_id, crate::GOLDEN_GAMMA)
}

/// Estimated full wander-cycle wall-time for an agent (desk dwell + two walk
/// legs + one waypoint dwell).
pub fn est_wander_cycle_ms(agent_id: AgentId) -> u64 {
    seated_dwell_ms(agent_id) + 2 * WANDER_WALK_EST_MS + WANDER_DWELL_EST_MS
}

/// Per-agent wander personality derived from the agent's id hash.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Personality {
    /// Probability (in percent) that this agent takes a trip on a given cycle.
    pub trip_chance_pct: u8,
    /// Probability (in percent) that a trip is aimless wander rather than a
    /// lounge waypoint.
    pub aimless_pref_pct: u8,
}

const TRIP_CHANCE_SPAN_PCT: u64 = 36;
const AIMLESS_PREF_SPAN_PCT: u64 = 51;

/// Derives an agent's wander `Personality` from its id hash.
pub(crate) fn personality_for(agent_id: AgentId) -> Personality {
    let h = agent_id.raw();
    Personality {
        trip_chance_pct: (25 + (h % TRIP_CHANCE_SPAN_PCT)) as u8,
        aimless_pref_pct: ((h >> 8) % AIMLESS_PREF_SPAN_PCT) as u8,
    }
}

/// What an agent decides anew each wander cycle, each by a draw of its own, so
/// that no decision tells how another went.
#[derive(Debug, Clone, Copy)]
enum CycleDraw {
    Trip = 1,
    Aimless,
    Waypoint,
}

impl CycleDraw {
    fn of(self, agent_id: AgentId, cycle_n: u64) -> u64 {
        crate::splitmix_draw(agent_id.raw() ^ cycle_n, self as u64)
    }
}

/// Deterministic per-(agent, cycle) decision: does this agent take a wander
/// trip on this cycle, or stay seated?
pub fn takes_trip(agent_id: AgentId, cycle_n: u64) -> bool {
    let p = personality_for(agent_id);
    CycleDraw::Trip.of(agent_id, cycle_n) % 100 < u64::from(p.trip_chance_pct)
}

/// Per-(agent, cycle) decision: when the agent takes a trip, is it an aimless
/// wander (random cubicle_aisle point) or a directed visit to a named waypoint?
pub fn is_aimless_cycle(agent_id: AgentId, cycle_n: u64) -> bool {
    let p = personality_for(agent_id);
    CycleDraw::Aimless.of(agent_id, cycle_n) % 100 < u64::from(p.aimless_pref_pct)
}

/// Per-(agent, cycle) waypoint index. Only meaningful when `takes_trip` is
/// true AND `is_aimless_cycle` is false.
#[deny(
    clippy::cast_possible_truncation,
    reason = "a hash picks through `crate::spread`, alike on every target"
)]
pub fn waypoint_index_for_cycle(agent_id: AgentId, cycle_n: u64, num_waypoints: usize) -> usize {
    crate::spread(CycleDraw::Waypoint.of(agent_id, cycle_n), num_waypoints)
}

/// The pose an agent renders this frame — the output of pose derivation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Pose {
    /// Seated at the desk, idle.
    SeatedIdle,
    /// Seated at the desk, typing; the sim steps its frame on the floor's
    /// beat.
    SeatedTyping,
    /// At a lounge waypoint; the concrete sprite depends on the kind.
    AtWaypoint {
        /// Index of the target waypoint.
        wp: usize,
        /// Kind of the target waypoint (selects the concrete sprite).
        kind: WaypointKind,
        /// Its trip's [`WanderTarget::dest`]: where a standing visitor stands, and
        /// the cell a sitter settles from.
        dest: Point,
    },
    /// Walking along the current leg, drawn on the segment it is on.
    Walking { segment: crate::physics::Segment },
    /// Standing at a random cubicle_aisle point (not at any waypoint).
    AimlessAt {
        /// Layout-pixel point the agent ambled to.
        dest: Point,
    },
    /// Lifted by a pointer, off the floor.
    Held {
        /// Layout-pixel point its feet hang at.
        at: Point,
    },
}

/// Per-(agent, cycle) seed for `pick_aimless_dest`.
pub(crate) fn aimless_wander_seed(agent_id: AgentId, cycle_n: u64) -> u64 {
    agent_id.raw() ^ cycle_n.wrapping_mul(PHI3_GAMMA)
}

/// Pick an aimless wander destination: a weighted zone choice, then
/// rejection-sampling within it for a cell it [`may_stop_at`](SceneLayout::may_stop_at). The weights are taste —
/// the window strip and pantry are where people drift on a break, the meeting
/// room is a rare drift-in. Falls back to the nearest such corridor-midline
/// cell, then to `home_desk`'s walk anchor — never a cell inside furniture.
pub(crate) fn pick_aimless_dest(layout: &SceneLayout, seed: u64, home_desk: HomeDesk) -> Point {
    let window_strip = Bounds {
        x: layout.cubicle_band.x,
        y: layout.top_margin + 1,
        width: layout.cubicle_band.width,
        height: 10,
    };
    let zones: [(Bounds, u16); 5] = [
        (window_strip, 30),
        (layout.pantry.map_or(window_strip, |p| p.bounds), 25),
        (layout.corridor, 20),
        (layout.cubicle_band, 15),
        (layout.meeting_room_bounds(0).unwrap_or(window_strip), 10),
    ];
    let total: u16 = zones.iter().map(|(_, w)| *w).sum();
    let mut roll = ((seed >> 32) as u16) % total;
    // What `roll` has left after every zone but the last lands in the last.
    let [rest @ .., last] = &zones;
    let zone = rest
        .iter()
        .find_map(|(b, w)| {
            if roll < *w {
                Some(b)
            } else {
                roll -= w;
                None
            }
        })
        .unwrap_or(&last.0);
    const AIMLESS_SAMPLE_ATTEMPTS: u64 = 32;
    for i in 0..AIMLESS_SAMPLE_ATTEMPTS {
        let h = seed
            .wrapping_add(i.wrapping_mul(crate::GOLDEN_GAMMA))
            .wrapping_mul(crate::MURMUR64A_M);
        let p = Point {
            x: zone.x + (h as u16) % zone.width.max(1),
            y: zone.y + ((h >> 16) as u16) % zone.height.max(1),
        };
        if layout.may_stop_at(p) {
            return p;
        }
    }
    // Randomised x so fallback agents spread out instead of clustering. The
    // midline is NOT guaranteed open (the vending / printer footprints sit in
    // the cubicle_aisle band), so scan outward from it for the nearest cell that is.
    let c = layout.corridor;
    let x_jitter = (seed as u16) % c.width.max(1);
    let base_x = c.x + x_jitter;
    let mid_y = c.y + c.height / 2;
    for d in 0..c.width {
        for x in [base_x.saturating_add(d), base_x.saturating_sub(d)] {
            let p = Point { x, y: mid_y };
            if layout.may_stop_at(p) {
                return p;
            }
        }
    }
    // Whole midline blocked (degenerate layout): the agent's own desk anchor is
    // a destination every consumer already handles — return it rather than hand
    // out a cell inside furniture.
    desk_walk_anchor_facing(home_desk.at, home_desk.facing, layout.inner)
}

/// The spots and places already spoken for, resolved where a destination is
/// CHOSEN: once two agents are drawn at one, the only way out is to slide one of
/// them aside, onto thin air or in a jump. Small by construction (at most one
/// entry per agent out on a named trip), so a linear scan beats hashing.
#[derive(Debug, Default, Clone)]
pub(crate) struct SpotClaims {
    /// The EXCLUSIVE waypoints: one holds exactly one occupant and is its OWN
    /// waypoint, whichever side they come by.
    spots: Vec<usize>,
    /// Where each visitor of a shared machine stands.
    places: Vec<Point>,
}

impl SpotClaims {
    /// Claim what a trip to waypoint `wp_idx`, of `kind`, ending at `dest` takes.
    pub(crate) fn claim(&mut self, wp_idx: usize, kind: WaypointKind, dest: Point) {
        if furniture_def(kind.furniture()).exclusive {
            self.spots.push(wp_idx);
        } else {
            self.places.push(dest);
        }
    }

    /// Whether some agent is already headed for (or occupying) this exclusive
    /// spot — always false for a shared machine, whose places are claimed.
    pub(crate) fn holds(&self, wp_idx: usize) -> bool {
        self.spots.contains(&wp_idx)
    }

    /// Whether a figure at `p` is drawn clear of everyone at a shared machine:
    /// `layout`'s insets push one that stands at their edge back in.
    fn leaves_room_at(&self, p: Point, layout: &SceneLayout) -> bool {
        let size = Size {
            w: CHARACTER_SPRITE_W,
            h: CHARACTER_SPRITE_H,
        };
        let drawn = |p| inside_insets(layout, Pivot::TopLeft, upright_top_left(p, size.w), size);
        let at = drawn(p);
        self.places
            .iter()
            .map(|&p| drawn(p))
            .all(|taken| at.x.abs_diff(taken.x) >= size.w || at.y.abs_diff(taken.y) >= size.h)
    }
}

/// How far apart two visitors of a shared machine stand: a sprite's width and a
/// pixel of daylight.
const STEP_ASIDE_DX: i16 = CHARACTER_SPRITE_W as i16 + 1;

/// Where a visitor of the shared machine at `machine` stands, `approach` the
/// cell it comes by: there, or a step aside of it. `None` once each is taken.
fn place_at_machine(
    layout: &SceneLayout,
    machine: Point,
    approach: Point,
    claimed: &SpotClaims,
) -> Option<Point> {
    let aside = |dx: i16| Point {
        x: approach.x.saturating_add_signed(dx),
        y: approach.y,
    };
    let beside = [aside(STEP_ASIDE_DX), aside(-STEP_ASIDE_DX)]
        .into_iter()
        .filter(|p| {
            // Beside the machine, one of the two steps leads into it.
            p.x.abs_diff(machine.x) >= approach.x.abs_diff(machine.x) && layout.may_stop_at(*p)
        });
    std::iter::once(approach)
        .chain(beside)
        .find(|p| claimed.leaves_room_at(*p, layout))
}

/// Resolve the wander destination for `(agent_id, cycle_n)` on `layout`, with
/// `origin` (the home desk) as the approach-side tiebreaker.
///
/// A named waypoint whose only reachable side is its excluded backrest (or a
/// fully-blocked obstacle) has no approach — this ambles aimlessly that cycle
/// instead of routing into the furniture.
pub(crate) fn resolve_wander_target(
    id: AgentId,
    cycle_n: u64,
    layout: &SceneLayout,
    origin: HomeDesk,
    claimed: &SpotClaims,
) -> WanderTarget {
    let amble = || WanderTarget {
        dest: pick_aimless_dest(layout, aimless_wander_seed(id, cycle_n), origin),
        kind: WanderKind::Aimless,
    };
    if is_aimless_cycle(id, cycle_n) {
        return amble();
    }
    let n = layout.waypoints.len();
    let first = waypoint_index_for_cycle(id, cycle_n, n);
    // A claimed seat isn't a destination, nor a machine with every place taken:
    // probe forward to the next free waypoint. A venue's seats are CONTIGUOUS in
    // `waypoints`, so the probe lands on a neighbouring seat of the SAME venue
    // first — "that chair's taken, I'll take the next one" — and only walks off
    // once the venue is full.
    for wp_idx in (0..n).map(|step| (first + step) % n) {
        if claimed.holds(wp_idx) {
            continue;
        }
        let wp = layout.waypoints[wp_idx];
        let furniture = wp.kind.furniture();
        let Some(approach) = layout.approach_point(furniture, wp.pos, origin.at, wp.facing) else {
            return amble();
        };
        let dest = if furniture_def(furniture).exclusive {
            Some(approach)
        } else {
            place_at_machine(layout, wp.pos, approach, claimed)
        };
        let Some(dest) = dest else {
            continue;
        };
        return WanderTarget {
            dest,
            kind: WanderKind::Named {
                wp_idx,
                kind: wp.kind,
                // The walk SETTLES from `dest` onto it and the sprite renders there.
                // `None` for obstacles — the agent stands AT `dest`.
                seat: crate::layout::seated_foot_cell(furniture, wp.pos, layout.inner),
            },
        };
    }
    amble()
}

/// Agents whose first trip, from `layout`'s first desk, is to its waypoint `to`.
#[cfg(test)]
pub(crate) fn first_trips_to(layout: &SceneLayout, to: usize) -> impl Iterator<Item = AgentId> {
    (0..8_000)
        .map(|i| AgentId::from_transcript_path(&format!("/p/trip{i}.jsonl")))
        .filter(move |&id| {
            let desk = layout.home_desks[0];
            let target = resolve_wander_target(id, 0, layout, desk, &SpotClaims::default());
            takes_trip(id, 0)
                && matches!(target.kind, WanderKind::Named { wp_idx, .. } if wp_idx == to)
        })
}

#[cfg(test)]
mod tests;
