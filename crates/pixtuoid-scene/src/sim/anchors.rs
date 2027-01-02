//! Where a figure is drawn: its sprite's top-left, breath included, its name
//! badge, its requires-action mark and its sleep z.
//!
//! Pure geometry — no `RgbBuffer`, no rendering.

use crate::effects::look::{
    REQUIRES_ACTION_MARK_1X, SLEEP_Z_1X, SLEEP_Z_MAX_DRIFT, SLEEP_Z_MAX_RISE,
};
use crate::layout::{Bounds, Pivot, SEAT_RENDER_Y_OFF, SceneLayout, Size};

use crate::layout::Point;
use crate::sim::seat::Seat;

use crate::layout::CHARACTER_SPRITE_W;

/// Where a desk's occupant RENDERS — the desk's seat cell put through the same
/// `Seat` model every other seat uses, so the chair, its occupant and the walk
/// that ends there cannot drift apart.
pub fn seated_top_left(
    desk: Point,
    sprite_w: u16,
    facing: crate::layout::Facing,
    inner: Bounds,
) -> Point {
    Seat::at_desk(desk, facing, inner).render_top_left(sprite_w)
}

/// One-pixel vertical bob on a `CYCLE_MS` cycle with a per-agent phase offset, so
/// static (seated / standing) characters look alive instead of frozen.
fn breath_offset_y(agent_id: pixtuoid_core::AgentId, beat: crate::anim::Beat) -> u16 {
    let elapsed_ms = beat.ms();
    const CYCLE_MS: u64 = 4500;
    let offset_ms = agent_id.raw() % CYCLE_MS;
    let phase = elapsed_ms.wrapping_add(offset_ms) % CYCLE_MS;
    if phase < CYCLE_MS / 2 { 0 } else { 1 }
}

pub(crate) fn with_breath(
    top_left: Point,
    agent_id: pixtuoid_core::AgentId,
    beat: crate::anim::Beat,
) -> Point {
    Point {
        x: top_left.x,
        y: top_left.y.saturating_sub(breath_offset_y(agent_id, beat)),
    }
}

/// Top-left of a back-view sitter on a mirror_vertical'd couch — higher than a
/// front-view seat's because `back_couch.sprite` has no transparent
/// head/face area (hair extends across all top rows), so sitting it lower
/// overlaps the couch back row.
pub(crate) fn back_couch_top_left(wp: Point, sprite_w: u16) -> Point {
    Point {
        x: wp.x.saturating_sub(sprite_w / 2),
        y: wp.y.saturating_sub(SEAT_RENDER_Y_OFF),
    }
}

/// Nudge a sprite so the whole frame lands inside `area`, answering in the
/// SAME pivot space `pos` came in.
///
/// It moves a figure's paint top-left, never its sim position (invariant #6).
pub(crate) fn keep_sprite_inside(pivot: Pivot, pos: Point, size: Size, area: Bounds) -> Point {
    let (east, south) = (area.right(), area.bottom());
    // `min` before `max` in both arms: on an area narrower than the sprite the
    // lower bound wins instead of `clamp`'s inverted-range panic.
    match pivot {
        Pivot::Center => Point {
            x: pos
                .x
                .min(east.saturating_sub(size.w.div_ceil(2)))
                .max(area.x + size.w / 2),
            y: pos
                .y
                .min(south.saturating_sub(size.h.div_ceil(2)))
                .max(area.y + size.h / 2),
        },
        Pivot::TopLeft => Point {
            x: pos.x.min(east.saturating_sub(size.w)).max(area.x),
            y: pos.y.min(south.saturating_sub(size.h)).max(area.y),
        },
    }
}

/// `pos`, in `pivot` space, moved so a `size` frame lands inside `layout`'s
/// insets: the one fit every figure's placement takes.
pub(crate) fn inside_insets(layout: &SceneLayout, pivot: Pivot, pos: Point, size: Size) -> Point {
    keep_sprite_inside(pivot, pos, size, layout.inner)
}

/// Where a figure of `size` drawn at `top_left` hangs its name badge: over its
/// top-centre, and no lower than `ceiling`.
pub(crate) fn badge_anchor(top_left: Point, size: Size, ceiling: Option<u16>) -> Point {
    Point {
        x: top_left.x + size.w / 2,
        y: ceiling.map_or(top_left.y, |row| top_left.y.min(row)),
    }
}

/// The top-left of a `size` box beside the figure whose badge hangs from
/// `anchor`: level with it and past the figure's east side, or as near that as
/// `layout`'s insets leave room.
fn beside(anchor: Point, size: Size, layout: &SceneLayout) -> Point {
    let at = Point {
        x: anchor.x + CHARACTER_SPRITE_W / 2,
        y: anchor.y,
    };
    inside_insets(layout, Pivot::TopLeft, at, size)
}

pub(crate) fn mark_top_left(anchor: Point, layout: &SceneLayout) -> Point {
    let size = Size {
        w: REQUIRES_ACTION_MARK_1X.width(),
        h: REQUIRES_ACTION_MARK_1X.height(),
    };
    beside(anchor, size, layout)
}

/// Where the z [`beside`] a sleeper sets off from: the foot of a box that holds
/// its whole rise and drift, so the badge covers none of it and no edge cuts it.
pub(crate) fn sleep_z_foot(anchor: Point, layout: &SceneLayout) -> Point {
    let size = Size {
        w: SLEEP_Z_1X.width() + SLEEP_Z_MAX_DRIFT,
        h: SLEEP_Z_MAX_RISE + SLEEP_Z_1X.height(),
    };
    let top = beside(anchor, size, layout);
    Point {
        y: top.y + size.h,
        ..top
    }
}

/// A test oracle: the sprite's default-size top-left, re-derived from the pose
/// alone.
#[cfg(test)]
pub(crate) fn character_top_left(
    agent: &pixtuoid_core::AgentSlot,
    layout: &crate::layout::SceneLayout,
    now: std::time::SystemTime,
    rctx: &mut crate::pose::RouteCtx<'_>,
) -> Option<Point> {
    let desk = layout.home_desk_of(agent)?;
    use crate::layout::upright_top_left;
    use crate::pose::Pose;
    let pose = crate::pose::derive_with_routing(agent, now, layout, rctx)?;
    let w = CHARACTER_SPRITE_W;
    let top_left = match pose {
        Pose::SeatedIdle | Pose::SeatedTyping => {
            seated_top_left(desk.at, w, desk.facing, layout.inner)
        }
        Pose::AtWaypoint { wp, dest, .. } => {
            Seat::of_visitor(layout.waypoints.get(wp)?, dest).render_top_left(w)
        }
        Pose::AimlessAt { dest: at } | Pose::Held { at } => upright_top_left(at, w),
        Pose::Walking { segment, .. } => upright_top_left(segment.at(), w),
    };
    Some(inside_insets(
        layout,
        Pivot::TopLeft,
        top_left,
        Size {
            w,
            h: crate::layout::CHARACTER_SPRITE_H,
        },
    ))
}
