//! Per-furniture approach geometry: where does an agent stand when it visits a
//! waypoint?
//!
//! The waypoint's `pos` is the furniture's geometric CENTER, which for obstacle
//! furniture is a blocked cell — an agent can't stand on it. [`approach_cells`]
//! answers the nearest cell its legs reach, clear of the art, on each side the
//! furniture is used from.

use std::ops::RangeInclusive;

use super::decor::{Facing, Furniture, WaypointKind, furniture_def};
use super::reach::ReachSet;
use super::{Point, Size};
use crate::walkable::WalkableMask;

/// How far past `half + def.stand_clearance()` to keep probing for a reachable
/// cell before giving up on a side.
const STAND_SCAN: i32 = 4;

/// A seat body (sofa) is wider than an appliance footprint, so its side approach
/// cells sit farther out than [`STAND_SCAN`] would reach.
const SEAT_APPROACH_SCAN: i32 = 14;

/// The four cardinal unit axes (N, S, W, E).
const CARDINAL_DIRS: [(i32, i32); 4] = [(0, -1), (0, 1), (-1, 0), (1, 0)];

/// Squared Euclidean distance, in `i64` to avoid `u16` overflow before squaring;
/// never sqrt'd, only compared.
pub(super) fn squared_distance(from: Point, to: Point) -> u64 {
    let ex = i64::from(from.x) - i64::from(to.x);
    let ey = i64::from(from.y) - i64::from(to.y);
    (ex * ex + ey * ey) as u64
}

/// Ground-footprint `(w, h)` the walkable mask stamps for a waypoint, or `None`
/// for slots that add no obstacle. `Pantry` is special-cased: its counter scales
/// with terminal width, so it isn't a static [`furniture_def`] row.
pub(super) fn obstacle_footprint(kind: WaypointKind, pantry_counter_size: Size) -> Option<Size> {
    if matches!(kind, WaypointKind::Pantry) {
        return Some(pantry_counter_size);
    }
    furniture_def(kind.furniture()).footprint
}

/// The ground a visitor's legs take it over.
#[derive(Debug, Clone, Copy)]
pub(super) struct Footing<'a> {
    pub(super) mask: &'a WalkableMask,
    pub(super) reachable: &'a ReachSet,
    pub(super) pantry_counter_size: Size,
}

impl Footing<'_> {
    /// The first A\*-REACHABLE walkable cell `dists` away from `from` along
    /// `(dx, dy)`, or `None` when that side offers none.
    ///
    /// Steps DEEPER through the contiguous walkable run past a coarse-rejected EDGE
    /// cell (a back-row desk's gap edge is walkable yet ReachSet-rejected, and
    /// dropping the whole side there loses a real approach). Once inside the run the
    /// first blocked pixel STOPS the scan, so it can never hop a SECOND obstacle
    /// onto a far strip — that would resurrect a back-side approach.
    fn first_reachable_on_side(
        self,
        from: Point,
        (dx, dy): (i32, i32),
        dists: RangeInclusive<i32>,
    ) -> Option<Point> {
        let mut entered = false;
        for dist in dists {
            let c = Point {
                x: u16::try_from(i32::from(from.x) + dx * dist).ok()?,
                y: u16::try_from(i32::from(from.y) + dy * dist).ok()?,
            };
            if self.mask.is_walkable(c.x, c.y) {
                entered = true;
                if self.reachable.reaches(c) {
                    return Some(c);
                }
            } else if entered {
                return None;
            }
        }
        None
    }
}

/// Extent [`approach_cells`] scans past for obstacle furniture — the VISUAL
/// (whole sprite), so the approach cell lands clear of everything drawn. NOT the
/// mask footprint, a shallow south strip: deriving the stand distance from it
/// would pull the user INSIDE the sprite. `None` for kinds with no ground
/// footprint (seats / wall decor).
///
/// INVARIANT: the `visual/2` half-extent derived from this assumes
/// `Pivot::Center` placement. A future `TopLeft`-placed obstacle waypoint would
/// compute the stand cell off a wrong center and must pass a center, not the raw
/// origin.
fn approach_clearance_extent(kind: Furniture, pantry_counter_size: Size) -> Option<Size> {
    if matches!(kind, Furniture::Pantry) {
        return Some(pantry_counter_size);
    }
    let def = furniture_def(kind);
    def.footprint.map(|_| def.visual)
}

/// Where furniture `kind` at `pos` can be visited from: on each side
/// `ApproachSides` allows, rotated by `facing`, the nearest cell A\* reaches —
/// beside a seat, past an obstacle's sprite. None at all when it is walled in;
/// a seat's back is never offered, since you can't sit by climbing over it.
pub(super) fn approach_cells(
    footing: Footing<'_>,
    kind: Furniture,
    pos: Point,
    facing: Facing,
) -> impl Iterator<Item = Point> {
    let def = furniture_def(kind);
    CARDINAL_DIRS
        .into_iter()
        .filter(move |&dir| def.approach.allows(facing, dir))
        .filter_map(move |dir| {
            let dists = if def.occupies_pos {
                1..=SEAT_APPROACH_SCAN
            } else {
                let extent = approach_clearance_extent(kind, footing.pantry_counter_size)?;
                let half = if dir.0 != 0 { extent.w } else { extent.h } / 2;
                let nearest = i32::from(half + def.stand_clearance());
                nearest..=nearest + STAND_SCAN
            };
            footing.first_reachable_on_side(pos, dir, dists)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::walkable::WalkableMaskBuilder;

    #[test]
    fn overhanging_obstacle_stand_clearance_uses_visual_not_footprint() {
        let booth = furniture_def(Furniture::PhoneBooth);
        let ext = approach_clearance_extent(Furniture::PhoneBooth, Size { w: 0, h: 0 })
            .expect("booth is an approachable obstacle");
        assert_eq!(
            ext.h, booth.visual.h,
            "stand clearance must use the visual height, not the footprint"
        );
        assert!(
            ext.h > booth.footprint.unwrap().h,
            "visual extent ({}) must exceed the shallow footprint's ({})",
            ext.h,
            booth.footprint.unwrap().h
        );
        let ext = approach_clearance_extent(Furniture::StandingDesk, Size { w: 0, h: 0 }).unwrap();
        assert_eq!(ext.h, furniture_def(Furniture::StandingDesk).visual.h);
    }

    /// Build an open mask with a centred obstacle stamped with the pad `mask.rs`
    /// gives a waypoint.
    fn mask_with_obstacle(w: u16, h: u16, pos: Point, fw: u16, fh: u16) -> WalkableMask {
        let mut m = WalkableMaskBuilder::new_open(w, h);
        m.mark_blocked(
            pos.x - fw / 2,
            pos.y - fh / 2,
            fw,
            fh,
            furniture_def(Furniture::Pantry).pad,
        );
        m.freeze()
    }

    /// The sides `kind` at `pos` facing `facing` offers on `m`, reached from
    /// `from`, as offsets from it.
    fn sides(
        m: &WalkableMask,
        from: Point,
        kind: Furniture,
        pos: Point,
        facing: Facing,
    ) -> Vec<(i32, i32)> {
        let footing = Footing {
            mask: m,
            reachable: &ReachSet::from_mask(m, from),
            pantry_counter_size: Size { w: 32, h: 10 },
        };
        approach_cells(footing, kind, pos, facing)
            .map(|c| {
                assert!(m.is_walkable(c.x, c.y), "{c:?} is blocked");
                (
                    i32::from(c.x) - i32::from(pos.x),
                    i32::from(c.y) - i32::from(pos.y),
                )
            })
            .collect()
    }

    #[test]
    fn an_obstacle_offers_a_cell_clear_of_its_pad_on_each_side() {
        let pos = Point { x: 50, y: 50 };
        let m = mask_with_obstacle(100, 100, pos, 32, 10);
        let from = Point { x: 5, y: 5 };
        let offered = sides(&m, from, Furniture::Pantry, pos, Facing::South);
        let ways: Vec<_> = (offered.iter())
            .map(|(dx, dy)| (dx.signum(), dy.signum()))
            .collect();
        assert_eq!(ways, CARDINAL_DIRS, "{offered:?}");
    }

    #[test]
    fn real_layout_obstacle_stand_is_a_reachable_allowed_off_visual_cell() {
        use crate::layout::{HomeDesk, SceneLayout};
        let obstacle = |k| {
            !matches!(
                k,
                WaypointKind::Couch
                    | WaypointKind::MeetingSofa
                    | WaypointKind::MeetingChair
                    | WaypointKind::Island
            )
        };
        for (bw, bh) in [
            (160u16, 120u16),
            (192, 160),
            (240, 160),
            (256, 200),
            (200, 140),
        ] {
            for seed in 0..16u64 {
                let Some(l) =
                    SceneLayout::compute(crate::layout::Viewport::full(bw, bh), Some(6), seed)
                else {
                    continue;
                };
                for &HomeDesk { at: desk, .. } in &l.home_desks {
                    for wp in l.waypoints.iter().filter(|w| obstacle(w.kind)) {
                        let Some(s) =
                            l.approach_point(wp.kind.furniture(), wp.pos, desk, wp.facing)
                        else {
                            continue;
                        };
                        assert!(
                            l.walkable.is_walkable(s.x, s.y),
                            "{bw}x{bh} seed {seed}: {:?} stand {s:?} not walkable",
                            wp.kind
                        );
                        assert!(
                            l.reachable.reaches(s),
                            "{bw}x{bh} seed {seed}: {:?} stand {s:?} not coarse-reachable",
                            wp.kind
                        );
                        let dx = i32::from(s.x) - i32::from(wp.pos.x);
                        let dy = i32::from(s.y) - i32::from(wp.pos.y);
                        let dir = if dx.abs() >= dy.abs() {
                            (dx.signum(), 0)
                        } else {
                            (0, dy.signum())
                        };
                        let def = furniture_def(wp.kind.furniture());
                        assert!(
                            def.approach.allows(wp.facing, dir),
                            "{bw}x{bh} seed {seed}: {:?} stand {s:?} on a FORBIDDEN side {dir:?}",
                            wp.kind
                        );
                        // Read the visual from an INDEPENDENT authority, NOT
                        // `approach_clearance_extent` — the fn `approach_cells`
                        // itself uses to place the cell — or a visual→footprint
                        // regression would shift the placement AND this oracle
                        // together, leaving it toothless.
                        let visual = if wp.kind == WaypointKind::Pantry {
                            l.pantry_counter_size()
                        } else {
                            def.visual
                        };
                        let (half, off) = if dx != 0 {
                            (i32::from(visual.w) / 2, dx.abs())
                        } else {
                            (i32::from(visual.h) / 2, dy.abs())
                        };
                        assert!(
                            off >= half + i32::from(def.stand_clearance()),
                            "{bw}x{bh} seed {seed}: {:?} stand {s:?} sits INSIDE its visual \
                             (off {off} < half {half} + clearance {})",
                            wp.kind,
                            def.stand_clearance()
                        );
                    }
                }
            }
        }
    }

    /// `pos` this close to (0,0) drives the N/W probe below 0 before any
    /// walkable cell is found.
    #[test]
    fn a_side_past_the_buffers_edge_offers_nothing() {
        let pos = Point { x: 2, y: 2 };
        let m = mask_with_obstacle(100, 100, pos, 4, 4);
        let offered = sides(
            &m,
            Point { x: 90, y: 90 },
            Furniture::Pantry,
            pos,
            Facing::South,
        );
        assert!(
            !offered.is_empty() && offered.iter().all(|&(dx, dy)| dx > 0 || dy > 0),
            "{offered:?}"
        );
    }

    #[test]
    fn a_walled_side_offers_nothing() {
        // A vending machine recessed into a wall: everything down to y=54 is
        // blocked, so N/E/W are walled and only the south side is open.
        let pos = Point { x: 50, y: 50 };
        let mut m = WalkableMaskBuilder::new_open(100, 100);
        m.mark_blocked(0, 0, 100, 54, 0);
        let offered = sides(
            &m.freeze(),
            Point { x: 50, y: 80 },
            Furniture::VendingMachine,
            pos,
            Facing::South,
        );
        assert!(matches!(offered[..], [(0, 1..)]), "{offered:?}");
    }

    #[test]
    fn a_seat_is_never_approached_through_its_back() {
        let pos = Point { x: 50, y: 50 };
        let m = WalkableMaskBuilder::new_open(100, 100).freeze();
        for (facing, back) in [(Facing::South, (0, -1)), (Facing::North, (0, 1))] {
            let offered = sides(
                &m,
                Point { x: 5, y: 5 },
                Furniture::MeetingSofa,
                pos,
                facing,
            );
            assert_eq!(offered.len(), 3, "{facing:?}: {offered:?}");
            assert!(
                !offered.contains(&back),
                "{facing:?}: its back is offered, {offered:?}"
            );
        }
    }

    #[test]
    fn seat_approach_is_never_behind_the_backrest_on_real_layouts() {
        use crate::layout::{HomeDesk, SceneLayout};
        for (w, h) in [(120u16, 96u16), (160, 120), (192, 160), (240, 160)] {
            for seed in 0..4u64 {
                let Some(l) =
                    SceneLayout::compute(crate::layout::Viewport::full(w, h), Some(4), seed)
                else {
                    continue;
                };
                for &HomeDesk { at: desk, .. } in &l.home_desks {
                    for wp in &l.waypoints {
                        let def = furniture_def(wp.kind.furniture());
                        if !def.occupies_pos {
                            continue;
                        }
                        let Some(a) =
                            l.approach_point(wp.kind.furniture(), wp.pos, desk, wp.facing)
                        else {
                            continue;
                        };
                        let dx = i32::from(a.x) - i32::from(wp.pos.x);
                        let dy = i32::from(a.y) - i32::from(wp.pos.y);
                        let dir = if dx.abs() >= dy.abs() {
                            (dx.signum(), 0)
                        } else {
                            (0, dy.signum())
                        };
                        assert!(
                            def.approach.allows(wp.facing, dir),
                            "{w}x{h} seed{seed}: {:?} at {:?} (facing {:?}) approach {a:?} is on \
                             a FORBIDDEN side {dir:?} — a back-approach was chosen",
                            wp.kind,
                            wp.pos,
                            wp.facing,
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn a_seat_open_only_at_its_back_has_no_way_in() {
        let pos = Point { x: 50, y: 50 };
        let mut m = WalkableMaskBuilder::new_open(100, 100);
        m.mark_blocked(0, 0, 100, 100, 0);
        m.mark_walkable(48, 54, 5, 44); // a corridor SOUTH, behind the backrest
        let offered = sides(
            &m.freeze(),
            Point { x: 50, y: 90 },
            Furniture::MeetingSofa,
            pos,
            Facing::North,
        );
        assert!(offered.is_empty(), "{offered:?}");
    }

    #[test]
    fn def_footprint_matches_obstacle_footprint() {
        let dummy = Size { w: 32, h: 10 };
        for &kind in WaypointKind::ALL {
            if kind == WaypointKind::Pantry {
                continue;
            }
            assert_eq!(
                furniture_def(kind.furniture()).footprint,
                obstacle_footprint(kind, dummy),
                "{kind:?}: furniture_def.footprint must equal obstacle_footprint",
            );
        }
    }

    #[test]
    fn approachable_obstacle_resolves_clearance_extent() {
        let dummy = Size { w: 32, h: 10 };
        for &kind in WaypointKind::ALL {
            let def = furniture_def(kind.furniture());
            let has_footprint = def.footprint.is_some() || kind == WaypointKind::Pantry;
            if has_footprint && !def.occupies_pos {
                assert!(
                    approach_clearance_extent(kind.furniture(), dummy).is_some(),
                    "{kind:?}: an approachable obstacle must resolve a clearance extent",
                );
            }
        }
    }

    #[test]
    fn dwell_range_is_nonzero() {
        // pose::dwell_ms does `% range.max(1)`, so a zero range would silently
        // collapse the jitter.
        for &kind in WaypointKind::ALL {
            assert!(
                furniture_def(kind.furniture()).dwell.range_ms > 0,
                "{kind:?}: dwell range must be > 0",
            );
        }
    }

    #[test]
    fn pod_and_waypoint_twins_resolve_to_one_furniture_row() {
        use crate::layout::PodDecor;
        for (pod, wp) in [
            (PodDecor::PhoneBooth, WaypointKind::PhoneBooth),
            (PodDecor::StandingDesk, WaypointKind::StandingDesk),
        ] {
            assert_eq!(
                pod.furniture(),
                wp.furniture(),
                "{pod:?}/{wp:?}: pod + waypoint twins must share one Furniture row",
            );
        }
    }

    #[test]
    fn a_side_scan_steps_through_a_dead_edge_but_never_hops_a_second_obstacle() {
        let mut m = WalkableMaskBuilder::new_open(40, 40);
        // Seat body rows 19-20, a 1-cell pocket at row 21 sealed on all four
        // sides (walkable, unreachable), a second body rows 22-23, floor beyond.
        m.mark_blocked(8, 19, 5, 2, 0);
        m.mark_blocked(8, 22, 5, 2, 0);
        m.mark_blocked(9, 21, 1, 1, 0);
        m.mark_blocked(11, 21, 1, 1, 0);
        let m = m.freeze();
        let reachable = ReachSet::from_mask(&m, Point { x: 2, y: 2 });
        let seat = Point { x: 10, y: 18 };
        assert!(m.is_walkable(10, 21), "the pocket cell is walkable");
        assert!(
            !reachable.reaches(Point { x: 10, y: 21 }),
            "the sealed pocket must be coarse-unreachable, or the rig proves nothing"
        );
        let footing = Footing {
            mask: &m,
            reachable: &reachable,
            pantry_counter_size: Size { w: 0, h: 0 },
        };
        let side = |dir| footing.first_reachable_on_side(seat, dir, 1..=SEAT_APPROACH_SCAN);
        assert_eq!(
            side((0, 1)),
            None,
            "the scan must stop at the blocked pixel ending the run, not reach the \
             far floor past a second obstacle"
        );
        assert_eq!(
            side((0, -1)),
            Some(Point { x: 10, y: 17 }),
            "an unobstructed side returns its first reachable cell"
        );
    }

    #[test]
    fn waypoint_kind_all_is_unique_and_complete() {
        use std::collections::HashSet;
        let set: HashSet<_> = WaypointKind::ALL.iter().copied().collect();
        assert_eq!(
            set.len(),
            WaypointKind::ALL.len(),
            "ALL contains duplicates"
        );
        // furniture_def's match is compiler-forced exhaustive; this count catches
        // a variant added there but not to ALL.
        assert_eq!(
            WaypointKind::ALL.len(),
            10,
            "a WaypointKind variant was added/removed — update ALL",
        );
    }
}
