//! A glazed alcove behind a regular desk. The paint rectangle includes the
//! upright glass. Only the feet of the panels take up floor space.
use pixtuoid_core::state::FloorLocalDeskIndex;

use super::decor::{DESK_GROUND_H, DESK_GROUND_W};
use super::{
    Bounds, Facing, Furniture, Point, ReachSet, SceneLayout, approach_point,
    desk_walk_anchor_facing,
};
use crate::walkable::WalkableMask;

// Fit in the column between a desk and its filing cabinet.
const SIDE: u16 = 1;
const REAR: u16 = 4;
pub(crate) const GLASS: u16 = 9;
const OPENING: u16 = 6;

/// Edges of the side walls and of the open doorway, from west to east.
pub(crate) fn edges(width: u16) -> [u16; 6] {
    let panel = (width - OPENING) / 2;
    [0, SIDE, panel, width - panel, width - SIDE, width]
}

fn shell(desk: Point, inner: Bounds) -> Option<Bounds> {
    let bounds = Bounds {
        x: desk.x.checked_sub(SIDE)?,
        y: desk.y.checked_sub(REAR + GLASS)?,
        width: DESK_GROUND_W + 2 * SIDE,
        height: DESK_GROUND_H + REAR + GLASS,
    };
    (bounds.x >= inner.x
        && bounds.y >= inner.y
        && bounds.x.checked_add(bounds.width)? <= inner.right()
        && bounds.y.checked_add(bounds.height)? <= inner.bottom())
    .then_some(bounds)
}

impl SceneLayout {
    /// Try each requested seat once in floor order. A rejected wall has no
    /// pixels, no obstacle and no effect on later candidates.
    pub(crate) fn add_private_offices(&mut self, seats: &[FloorLocalDeskIndex]) {
        for &seat in seats {
            let Some(desk) = self.home_desk(seat) else {
                continue;
            };
            if desk.facing != Facing::South {
                continue;
            }
            let Some(b) = shell(desk.at, self.inner) else {
                continue;
            };
            if self.private_desks.values().any(|other| b.overlaps(*other))
                || self.fixtures().any(|f| {
                    f.kind != super::roster::FixtureKind::Desk(seat) && b.overlaps(f.visual)
                })
            {
                continue;
            }
            let mut walls = self.walkable.to_builder();
            let y = b.y + GLASS;
            let [left, west, door, jamb, east, right] = edges(b.width);
            for (start, end) in [(left, west), (east, right)] {
                walls.mark_blocked(b.x + start, y, end - start, b.height - GLASS, 0);
            }
            for (start, end) in [(left, door), (jamb, right)] {
                walls.mark_blocked(b.x + start, y, end - start, 1, 0);
            }
            let mask = walls.freeze();
            if let Some(reach) = self.office_routes(&mask) {
                self.private_desks.insert(seat, b);
                self.walkable = mask;
                self.reachable = reach;
            }
        }
    }

    /// Pixel connectivity alone can leave a passage too thin for the router.
    fn office_routes(&self, mask: &WalkableMask) -> Option<ReachSet> {
        let seed = self.door_threshold;
        if !mask.is_walkable(seed.x, seed.y)
            || !super::compute::unreachable_walkable_cells(mask, seed).is_empty()
        {
            return None;
        }
        let reach = ReachSet::from_mask(mask, seed);
        let stranded = |kind, pos, facing| {
            approach_point(
                kind,
                pos,
                facing,
                self.pantry_counter_size(),
                mask,
                seed,
                &reach,
            ) == pos
        };
        for d in &self.home_desks {
            let chair = desk_walk_anchor_facing(d.at, d.facing, self.inner);
            if stranded(Furniture::Desk, chair, d.facing) {
                return None;
            }
        }
        for w in &self.waypoints {
            let kind = w.kind.furniture();
            if self.approach_point(kind, w.pos, seed, w.facing) != w.pos
                && stranded(kind, w.pos, w.facing)
            {
                return None;
            }
        }
        Some(reach)
    }
}
