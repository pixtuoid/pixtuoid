//! Zone-based scene layout for the top-down office — primitive geometry
//! only, no terminal deps.
//!
//! Splits a buf-pixel rectangle into quadrants (meeting / pantry /
//! cubicles / lounge), then computes per-agent home desks, named lounge
//! waypoints, decor positions, and a per-pixel walkability mask.

mod approach;
pub mod chrome;
mod coarse;
mod compute;
mod decor;
mod mask;
mod placement;
mod reach;
mod rooms;
pub(crate) mod roster;
mod windows;

pub(crate) use compute::PANTRY_COUNTER_LARGE_W;
pub use compute::min_layout_size;
pub(crate) use decor::{
    DwellWindow, SEAT_RENDER_Y_OFF, UPRIGHT_Y_OFF, desk_furniture_def, desk_seat_row,
    desk_walk_anchor_facing, seated_foot_cell, upright_top_left,
};
pub use decor::{
    Facing, Furniture, FurnitureDef, PlantKind, PodDecor, WallDecor, WaypointKind, furniture_def,
};
pub(crate) use decor::{repels_plants, seated_sort_row};
pub(crate) use placement::{Pivot, anchored_top_left, sort_row_at};
pub(crate) use reach::ReachSet;
pub(crate) use rooms::meeting::{
    COAT_HOOK_DX, COAT_RACK_BASE_DY, COAT_W, coat_rack_ground_at, coat_rack_rect_at,
};
pub(crate) use rooms::pantry::{
    COMPACT_COUNTER, LARGE_COUNTER, PANTRY_COUNTER_ANIMS, pantry_counter_anim,
};
pub(crate) use rooms::walls::Doorway;
pub(crate) use rooms::walls::{WALL_THICK_H, WALL_THICK_V, WallPiece};
pub use rooms::{MeetingRoom, MeetingTrio, PantryRoom};
pub use roster::Station;
pub(crate) use roster::StationArt;
pub(crate) use roster::{
    CLOCK, Depth, Fixture, NEON_PANEL_BORDER, NEON_PANEL_X, Tie, desk_chair_fixtures,
    desk_chair_sort_row, desk_chair_top_left, desk_fixtures, neon_panel, pod_decor_fixtures,
};
pub use roster::{FixtureKind, NEON_PANEL_INNER_H, NEON_PANEL_INNER_W, NEON_PANEL_W};
#[cfg(test)]
pub(crate) use roster::{NEON_PANEL_H, coffee_machine_cols};
// Painter tests tile walls no `SceneLayout` has.
pub(crate) use windows::{
    NEON_DOOR_WALL_W, TRIM_H, WINDOW_TOP, WindowBay, door_x, glass_rows, wall_trim_row,
    window_frame, window_posts, window_rows, window_run,
};
#[cfg(test)]
pub(crate) use windows::{WINDOW_W, window_bays, window_slots};
// `crate::pathfind`'s A* and `reach`'s BFS both ride these ONE definitions.
pub(crate) use coarse::{
    COARSE_CELL_SIZE, CoarseGraph, cell_anchor, cell_center, cell_dims, cell_holding,
    cell_walkable, grid_origin, routed_area, snap, snap_cell, snap_where,
};

use crate::walkable::WalkableMask;
use pixtuoid_core::state::{AgentSlot, FloorLocalDeskIndex};

/// The column or row past a box `len` long from `at`, in u32: it can lie one
/// past `u16::MAX`.
fn exclusive_end(at: u16, len: u16) -> u32 {
    u32::from(at) + u32::from(len)
}

/// Primitive rectangle — same shape as `ratatui::layout::Rect` so the binary
/// converts field-by-field without core paying for the ratatui dep.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Bounds {
    /// Left edge x, in buffer pixels.
    pub x: u16,
    /// Top edge y, in buffer pixels.
    pub y: u16,
    /// Width in pixels.
    pub width: u16,
    /// Height in pixels.
    pub height: u16,
}

impl Bounds {
    /// The column past its east edge.
    pub(crate) const fn right(self) -> u16 {
        self.x + self.width
    }

    /// The row past its south edge.
    pub(crate) const fn bottom(self) -> u16 {
        self.y + self.height
    }

    /// The least box holding both, its ends taken in u32 as [`Self::overlaps`]
    /// takes them, and its size clamped to `u16` (two boxes on one buffer
    /// never need more).
    pub(crate) fn union(self, other: Bounds) -> Bounds {
        let end = exclusive_end;
        let (x, y) = (self.x.min(other.x), self.y.min(other.y));
        let span = |from: u16, to: u32| u16::try_from(to - u32::from(from)).unwrap_or(u16::MAX);
        Bounds {
            x,
            y,
            width: span(x, end(self.x, self.width).max(end(other.x, other.width))),
            height: span(y, end(self.y, self.height).max(end(other.y, other.height))),
        }
    }

    /// Whether half-open box `self` holds pixel `p`.
    pub(crate) fn contains(self, p: Point) -> bool {
        self.overlaps(Bounds {
            x: p.x,
            y: p.y,
            width: 1,
            height: 1,
        })
    }

    /// Whether the two half-open boxes share a column, whatever their rows.
    pub(crate) fn shares_columns(self, other: Bounds) -> bool {
        Bounds {
            y: 0,
            height: 1,
            ..self
        }
        .overlaps(Bounds {
            y: 0,
            height: 1,
            ..other
        })
    }

    /// The box grown `dx` columns on each side, its west edge clamped at column 0.
    pub(crate) fn widened(self, dx: u16) -> Bounds {
        let x = self.x.saturating_sub(dx);
        Bounds {
            x,
            width: self.right() + dx - x,
            ..self
        }
    }
}

/// A position in buffer-pixel space (screen-space: east = +x, south = +y,
/// north = −y = the buffer top).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Point {
    /// Pixel column (east-positive).
    pub x: u16,
    /// Pixel row (south-positive; north is the buffer top).
    pub y: u16,
}

/// A width×height extent in pixels — named axes so a (w,h) tuple can't be
/// silently transposed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Size {
    /// Width in pixels.
    pub w: u16,
    /// Height in pixels.
    pub h: u16,
}

/// How far a painter's own chrome reaches in from each edge of the viewport:
/// under it the office paints only its floor, walls and sky, and places
/// nothing that carries information or takes a press.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Insets {
    /// From the north edge.
    pub top: u16,
    /// From the east edge.
    pub right: u16,
    /// From the south edge.
    pub bottom: u16,
    /// From the west edge.
    pub left: u16,
}

/// What a painter draws the office on: its whole extent, and the [`Insets`] its
/// chrome covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Viewport {
    /// The whole extent, in layout units.
    pub size: Size,
    /// What the painter's chrome covers, in layout units.
    pub insets: Insets,
}

impl Viewport {
    /// A `w`×`h` viewport no chrome covers.
    pub const fn full(w: u16, h: u16) -> Self {
        Self {
            size: Size { w, h },
            insets: Insets {
                top: 0,
                right: 0,
                bottom: 0,
                left: 0,
            },
        }
    }

    /// The area inside the insets, `None` where they leave none.
    pub(crate) fn inner(&self) -> Option<Bounds> {
        let Insets {
            top,
            right,
            bottom,
            left,
        } = self.insets;
        let width = self.size.w.checked_sub(left)?.checked_sub(right)?;
        let height = self.size.h.checked_sub(top)?.checked_sub(bottom)?;
        (width > 0 && height > 0).then_some(Bounds {
            x: left,
            y: top,
            width,
            height,
        })
    }
}

impl From<Size> for Viewport {
    /// A `size` viewport no chrome covers ([`Viewport::full`]).
    fn from(size: Size) -> Self {
        Self::full(size.w, size.h)
    }
}

/// An interior room wall's straight run, both ends inclusive and in order. It
/// names its axis because a one-cell run, the post a door flush with its run's
/// end leaves, could not say it with its ends alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WallSegment {
    /// An E-W run.
    Horizontal {
        /// Its row.
        y: u16,
        /// Its west end.
        x0: u16,
        /// Its east end.
        x1: u16,
    },
    /// A N-S run.
    Vertical {
        /// Its column.
        x: u16,
        /// Its north end.
        y0: u16,
        /// Its south end.
        y1: u16,
    },
}

/// A placed plant: its kind paired with its centre position.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlantItem {
    /// Which plant species/sprite.
    pub kind: PlantKind,
    /// Centre position in buffer pixels.
    pub pos: Point,
}

/// A placed wall decoration: its kind paired with its position.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WallDecorItem {
    /// Which wall decoration.
    pub kind: WallDecor,
    /// Position in buffer pixels.
    pub pos: Point,
}

/// A placed aisle/pod decoration: its kind paired with its centre position.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PodDecorItem {
    /// Which aisle/pod decoration.
    pub kind: PodDecor,
    /// Centre position in buffer pixels.
    pub pos: Point,
}

/// A named stop an agent can walk to and occupy — a lounge seat, appliance,
/// or meeting-room slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Waypoint {
    /// Where the occupant stands or sits (pixel-space).
    pub pos: Point,
    /// What kind of stop this is (seat, appliance, meeting slot, …).
    pub kind: WaypointKind,
    /// Direction the occupant faces here — `South` for the facing-neutral
    /// single-point waypoints, toward the table for meeting-room slots.
    pub facing: Facing,
    /// Meeting-room id this slot belongs to (`Some` for `MeetingSofa` /
    /// `MeetingChair`). Slots sharing a `room_id` form one group-chitchat venue.
    pub room_id: Option<usize>,
}

/// The lounge vignette placed as one unit. Couch + floor lamp + side table
/// share one fit gate (hence non-optional here); the aquarium
/// carries an EXTRA east-clearance gate against the elevator door, so it
/// stays `Option`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Lounge {
    /// Centre of the 3-seat couch sprite; the rug and side table are placed
    /// relative to it.
    pub couch_center: Point,
    /// Floor lamp, just east of the couch.
    pub floor_lamp: Point,
    /// Side table on the couch's opposite (west) flank.
    pub side_table: Point,
    /// Aquarium centre, east of the lamp against the north wall band — `None`
    /// when the elevator-door east clearance fails.
    pub fish_tank: Option<Point>,
}

/// The lounge rug's size.
const LOUNGE_RUG: Size = Size { w: 22, h: 7 };
/// How far south of the couch centre the lounge rug's centre sits, so it reaches
/// out in front of the couch.
const LOUNGE_RUG_DY: u16 = 3;

impl Lounge {
    /// The rug the couch stands on, ending by `ground_end`, the row the desks
    /// south of it start at.
    pub(crate) fn rug(&self, ground_end: u16) -> Bounds {
        let centre = Point {
            x: self.couch_center.x,
            y: self.couch_center.y + LOUNGE_RUG_DY,
        };
        let tl = anchored_top_left(Pivot::Center, centre, LOUNGE_RUG.w, LOUNGE_RUG.h);
        Bounds {
            x: tl.x,
            y: tl.y.min(ground_end.saturating_sub(LOUNGE_RUG.h)),
            width: LOUNGE_RUG.w,
            height: LOUNGE_RUG.h,
        }
    }
}

/// An agent's home desk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HomeDesk {
    /// Its top-left, where the pod grid places it.
    pub at: Point,
    /// Which way its occupant faces — the ONE authority painters and the
    /// approach/walk geometry share, so a seat is never drawn off its routed side.
    pub facing: Facing,
}

impl HomeDesk {
    /// What [`SceneLayout::approach_cells`] takes for it. The CHAIR, not the
    /// top-left the footprint is anchored at: a scan from that corner can't clear
    /// the body to the EAST. Its OWN facing, which rotates the canonical
    /// (facing-South) `ApproachSides`: a back-turned desk is approached from its
    /// south front, not walled off there.
    pub(crate) fn approached(self, inner: Bounds) -> (Furniture, Point, Facing) {
        let chair = desk_walk_anchor_facing(self.at, self.facing, inner);
        (Furniture::Desk, chair, self.facing)
    }
}

/// The computed office geometry for one floor — quadrant bounds, per-agent
/// desks, waypoints, decor, walls, and the walkability mask. Built once per
/// `(viewport, max_desks, floor_seed)`.
#[derive(Debug, Clone)]
pub struct SceneLayout {
    /// Buffer width in pixels this layout was computed for.
    pub buf_w: u16,
    /// Buffer height in pixels this layout was computed for.
    pub buf_h: u16,
    /// The area inside the viewport's insets, where everything stands: under
    /// them lie only the floor, the walls and the sky.
    pub inner: Bounds,
    /// The desk-pod quadrant — the bounds enclosing the cubicle grid.
    pub cubicle_band: Bounds,
    /// The cubicle-band-width horizontal aisle at the bottom of the desk pods —
    /// the appliance-placement region (vending/printer). Keep it distinct from
    /// `corridor`: same y/height, different x-extent.
    pub cubicle_aisle: Bounds,
    /// Per-agent home desks, indexed floor-locally (read via
    /// [`Self::home_desk`]).
    pub home_desks: Vec<HomeDesk>,
    /// Named stops (lounge seats, appliances, meeting slots) agents walk to.
    pub waypoints: Vec<Waypoint>,
    /// Placed potted plants.
    pub plants: Vec<PlantItem>,
    /// Decorations mounted on the walls (whiteboards, TVs, exit signs).
    pub wall_decor: Vec<WallDecorItem>,
    /// Decor items placed in the aisles between 2×2 desk pods.
    pub pod_decor: Vec<PodDecorItem>,
    /// The lounge vignette as ONE unit — `None` when it doesn't fit.
    pub lounge: Option<Lounge>,
    /// The office entry door's top-left cell, in the window wall's last slot.
    pub door: Point,
    /// The walkable cell just inside the door — the entry/exit waypoint.
    pub door_threshold: Point,
    /// Meeting rooms in floor order — the index IS the `room_id` every
    /// waypoint and painter joins on.
    pub meeting_rooms: Vec<MeetingRoom>,
    /// Each meeting room's coat rack, by its pole top, indexed as `meeting_rooms`:
    /// `None` for a room with no place for one.
    pub(crate) coat_racks: Vec<Option<Point>>,
    /// The pantry aggregate (bounds + counter size + island) — `None`
    /// on floors without a pantry (Dense dual-meeting).
    pub pantry: Option<PantryRoom>,
    /// Interior room-wall segments the painter draws and the mask blocks.
    pub room_walls: Vec<WallSegment>,
    /// The openings the wall resolver cut into `room_walls` — the painter
    /// draws door frames from these instead of re-inferring gaps from
    /// segment adjacency.
    pub(crate) doorways: Vec<Doorway>,
    /// `room_walls` as the mask stamps them and the painters draw them, their
    /// doorways framed: built once, here.
    pub(crate) wall_pieces: Vec<WallPiece>,
    /// Top offset in px reserved above the floor for the north wall+window
    /// band (and its carpet apron).
    pub top_margin: u16,
    /// The full-width horizontal corridor below the desk pods — the A\* router's
    /// preferred zone and the pet/mascot path.
    pub(crate) corridor: Bounds,
    /// Per-pixel walkability mask — the ground footprint every obstacle stamps,
    /// the surface routing runs over.
    pub walkable: WalkableMask,
    /// Coarse-cell reachable component (the walkable area an agent can A\*-route
    /// to) — consumed by `approach_cells` to offer a *reachable* approach side
    /// over a merely-walkable-but-walled-off one.
    pub(crate) reachable: ReachSet,
}

/// Integer percentage of `v`, floor semantics. Computed in u32: a bare
/// `v * n` overflows u16 once `v > u16::MAX / n`.
pub(crate) const fn pct(v: u16, n: u16) -> u16 {
    ((v as u32 * n as u32) / 100) as u16
}

/// The wider mask pad (px), around the solid pieces characters route AROUND rather
/// than scrape along.
pub(crate) const OBSTACLE_PAD_PX: u16 = 2;

/// The SMALLER mask pad of a piece that needs no routing buffer: a seat or appliance,
/// which paints over a visitor behind it; wall decor (an [`OBSTACLE_PAD_PX`] band would
/// inflate its blocked rect back to the full sprite width); a plant in a tight aisle.
const TIGHT_PAD_PX: u16 = 1;

/// The north wall+window band's visual bottom sits this many px ABOVE
/// `top_margin`; the rows in between render as carpet apron, not wall, so the
/// mask blocks only down to the band bottom. The mask and the visual read it
/// through [`wall_band_h`], or they drift.
pub(crate) const WALL_BAND_TO_TOP_MARGIN: u16 = 4;

/// The visible north wall band's height in px for a `top_margin`.
pub(crate) const fn wall_band_h(top_margin: u16) -> u16 {
    top_margin - WALL_BAND_TO_TOP_MARGIN
}

/// The rows the north wall's tallest piece needs above its trim row, from the
/// north edge inside the insets: the neon sign and the clock hang from the top,
/// and the window the door stands in runs down from [`WINDOW_TOP`] as tall as
/// the door.
const WALL_PIECES_H: u16 = {
    let sign = roster::NEON_PANEL_Y + roster::NEON_PANEL_H;
    let clock = roster::CLOCK_Y + CLOCK.h;
    let door = WINDOW_TOP + ELEVATOR_H;
    let hung = if sign > clock { sign } else { clock };
    if hung > door { hung } else { door }
};

/// The top margin's minimum depth below the insets in [`compute::top_margin`],
/// the apron under the wall band included, where the canvas's share would leave
/// too shallow a wall to hang its pieces.
pub(crate) const MIN_WALL_DEPTH: u16 = WALL_PIECES_H + TRIM_H + WALL_BAND_TO_TOP_MARGIN;

/// How many pixels of the pantry counter actually sit on the floor: only the
/// southern base contacts the ground, the receding cabinet tops + backsplash
/// are overhang (invariant #6), so a character routed behind the counter is
/// occluded by its own y-sorted sprite.
pub(crate) const PANTRY_FOOTPRINT_DEPTH: u16 = 3;

/// The desk BODY size in SLOT units — the grid-pitch pricing. SLOT ≠ GROUND:
/// the desk's blocked GROUND is the full sprite width (`decor::DESK_GROUND_W`,
/// side cabinets included) and the overhang rides the aisle, so every band-EDGE
/// clamp reads `DESK_GROUND_W`, not `DESK_W` (the #549 2px-overflow drift).
pub(crate) const DESK_W: u16 = 10;
/// Glass columns offset from the desk sprite's left edge.
pub(crate) const SCREEN_GLASS_COLS: std::ops::RangeInclusive<u16> = 4..=9;
/// Rows of desk SURFACE below `desk.y`; both desk sprites are cut to it.
pub(crate) const DESK_SURFACE_ROWS: u16 = 5;
pub(crate) const DESK_FRONT_ROWS: u16 = 1;
pub(crate) const DESK_LEG_ROWS: u16 = 2;

/// Desk body height in SLOT units — the N-S pod pitch; the blocked ground is
/// only `DESK_FOOT_H` deep.
pub(crate) const DESK_H: u16 = 6;

const _: () = assert!(
    DESK_H + 2 == DESK_SURFACE_ROWS + DESK_FRONT_ROWS + DESK_LEG_ROWS,
    "the desk's VISUAL height (DESK_H + 2) must equal the rows its art draws: \
     surface + front + legs"
);
/// The desk's ground-CONTACT depth (rows) — only the front edge / legs touch
/// the floor; the surface + monitor OVERHANG north (`ground_y: End`), so a
/// walker passes BEHIND the monitor and is occluded by the desk's own y-sort
/// (invariant #6). Distinct from `DESK_H`, which prices the slot.
pub(crate) const DESK_FOOT_H: u16 = 2;
/// Default character sprite width (px) — the ONE authority every
/// out-of-pixel_painter consumer centers on. Sprite BLIT sites still
/// pass the pack's REAL `frame.width`; this is the width-unknown fallback.
/// Lives in `layout` so `layout::decor` can read it without a module cycle.
pub const CHARACTER_SPRITE_W: u16 = 8;
/// Default character sprite height (px) — [`CHARACTER_SPRITE_W`]'s twin: the
/// fallback where the pack's real frame isn't threaded.
pub const CHARACTER_SPRITE_H: u16 = 12;
/// Elevator-door sprite width in buffer px, read by the layout, the wall's
/// window cut-out and the hover box; `every_hover_size_is_its_painted_sprite_size`
/// pins it to the door sprite.
pub const ELEVATOR_W: u16 = 16;
/// Elevator-door sprite height in buffer px — which sets the door's sort row.
pub const ELEVATOR_H: u16 = 14;

/// The buffer rows a half-block terminal cell shows.
pub const CELL_ROWS: u16 = 2;

/// The rows over a door whose top row is `door_y` that the terminal's floor
/// indicator writes its text across: the whole cell above the door's, on the
/// cells counted from `inner_top`, the north edge inside the insets.
pub(crate) fn floor_indicator_rows(door_y: u16, inner_top: u16) -> std::ops::Range<u16> {
    let top = ((door_y - inner_top) / CELL_ROWS).saturating_sub(1) * CELL_ROWS + inner_top;
    top..top + CELL_ROWS
}

/// What the floor indicator says on `floor`, every painter's: its number
/// between the arrows up and down, each hollow where no floor is that way.
#[doc(hidden)]
pub fn floor_indicator(floor: crate::floor::FloorPlace) -> [crate::display::Content; 3] {
    use crate::display::{Content, Icon};
    let above = floor.index() + 1 < floor.floors();
    let below = floor.index() > 0;
    [
        Content::Icon(if above { Icon::Up } else { Icon::NoUp }),
        Content::Text(format!(" F{} ", floor.index() + 1)),
        Content::Icon(if below { Icon::Down } else { Icon::NoDown }),
    ]
}

/// Where the exit sign hangs over a door at `door`: centred above its floor
/// indicator, or `None` where that would climb above the row [`WINDOW_TOP`]
/// under `inner_top`, the north edge inside the insets.
pub(crate) fn exit_sign_pos(door: Point, inner_top: u16) -> Option<Point> {
    let sign = furniture_def(WallDecor::ExitSign.furniture()).visual;
    let y = floor_indicator_rows(door.y, inner_top)
        .start
        .checked_sub(sign.h)?;
    (y >= inner_top + WINDOW_TOP).then_some(Point {
        x: door.x + (ELEVATOR_W - sign.w) / 2,
        y,
    })
}
/// NOT a cap — production layouts fill the buffer's physical space
/// (`max_desks: None`). This is the stable "one classic office worth of desks"
/// reference, and the `snapshot` example that renders the docs/CI media
/// baselines pins its scene to it.
pub const CLASSIC_OFFICE_DESKS: usize = 16;
/// An area no edge bounds, for a test that calls a function taking a layout's
/// `inner` or text area without a layout to take it from.
#[cfg(test)]
pub(crate) const BARE_OFFICE: Bounds = Bounds {
    x: 0,
    y: 0,
    width: u16::MAX,
    height: u16::MAX,
};
/// Test-facing alias for [`CLASSIC_OFFICE_DESKS`] — the named default
/// deterministic tests/snapshots pass as `Some(TEST_DEFAULT_DESKS)`.
#[cfg(test)]
pub(crate) const TEST_DEFAULT_DESKS: usize = CLASSIC_OFFICE_DESKS;
const MIN_DUAL_MEETING_H: u16 = 80;

/// Number of desks per side in a pod (`POD_SIDE * POD_SIDE` total).
pub(crate) const POD_SIDE: u16 = 2;
/// Gap between two desks inside the same pod — big enough that each desk
/// reads as its own workstation, not a merged blob.
pub(crate) const INTRA_POD_GAP_X: u16 = 12;
/// N-S gap between the two desks stacked in one pod (vertical counterpart to
/// [`INTRA_POD_GAP_X`]); sets the pod's inner height. Rows step by
/// `DESK_H + this`, and that STEP must stay EVEN or the pod's two rows land on
/// different half-block parities — so retuning either side needs both checked.
pub(crate) const INTRA_POD_GAP_Y: u16 = 6;
const _: () = assert!((DESK_H + INTRA_POD_GAP_Y).is_multiple_of(2));
/// Horizontal (E-W) gap between adjacent pod COLUMNS — wide enough to keep the
/// pod boundary visually distinct. Deliberately > the N-S gap: screens are
/// landscape, so spread wider horizontally and pack tighter vertically.
pub(crate) const INTER_POD_AISLE_X: u16 = 20;
/// Vertical (N-S) gap between adjacent pod ROWS. INTENTIONALLY < the E-W gap
/// (landscape screens — see `INTER_POD_AISLE_X`). Shrinking it breaks
/// `every_home_desk_approach_is_routable_from_the_door`: some desk is left
/// with no side to come to it by.
pub(crate) const INTER_POD_AISLE_Y: u16 = 18;
/// One pod column's west edge to the next's.
pub(crate) const POD_STRIDE_X: u16 =
    POD_SIDE * DESK_W + (POD_SIDE - 1) * INTRA_POD_GAP_X + INTER_POD_AISLE_X;
/// One pod row's north edge to the next's.
pub(crate) const POD_STRIDE_Y: u16 =
    POD_SIDE * DESK_H + (POD_SIDE - 1) * INTRA_POD_GAP_Y + INTER_POD_AISLE_Y;

impl SceneLayout {
    /// The office of floor `floor_seed` on `viewport`, laid out inside its
    /// insets; `None` where that area is narrower than the smallest office, or
    /// seats no desk below the top margin, a share of the whole canvas, and the caller
    /// paints a "terminal too small" message. `max_desks` caps the desk count: `None` fills the office to
    /// its physical capacity, `Some(n)` caps at `n` for deterministic
    /// tests/snapshots. The pod grid geometry is always the room's true
    /// capacity regardless of the cap.
    pub fn compute(viewport: Viewport, max_desks: Option<usize>, floor_seed: u64) -> Option<Self> {
        compute::compute(viewport, max_desks, floor_seed)
    }

    /// Is buffer pixel `(x, y)` walkable?
    pub fn is_walkable(&self, x: u16, y: u16) -> bool {
        self.walkable.is_walkable(x, y)
    }

    /// Typed accessor for a floor's home desk. `home_desks` is a
    /// FLOOR-LOCAL vector — index it through a `FloorLocalDeskIndex`.
    pub fn home_desk(&self, i: FloorLocalDeskIndex) -> Option<HomeDesk> {
        self.home_desks.get(i.0).copied()
    }

    /// The home desk of `agent`, one of the floor this lays out
    /// ([`FloorScene`](crate::floor::FloorScene)); `None` while it is unseated.
    pub(crate) fn home_desk_of(&self, agent: &AgentSlot) -> Option<HomeDesk> {
        self.home_desk(agent.desk?.index)
    }

    /// Is `p` clear of the furniture sprites that PAINT OVER it? Walkable is the
    /// GROUND rule (invariant #6), so the cell in front of a desk is legitimately
    /// walkable AND legitimately covered — fine to walk THROUGH, wrong to park in.
    pub(crate) fn is_visually_clear(&self, p: Point) -> bool {
        !self.fixtures().any(|f| {
            let covers = match f.kind {
                FixtureKind::Desk(_)
                | FixtureKind::Station { .. }
                | FixtureKind::Plant { .. }
                | FixtureKind::Pod { .. }
                // Not out as a class: the whiteboard is free-standing floor
                // furniture standing in an inter-pod aisle.
                | FixtureKind::Wall { .. }
                | FixtureKind::MeetingSofa { .. }
                | FixtureKind::MeetingTable { .. }
                | FixtureKind::MeetingChair { .. }
                | FixtureKind::LoungeCouch
                | FixtureKind::SideTable
                | FixtureKind::FloorLamp
                | FixtureKind::FishTank
                | FixtureKind::KitchenIsland => true,
                // Flat on the floor: whatever stands on them paints over them.
                FixtureKind::MeetingRug { .. }
                | FixtureKind::LoungeRug
                | FixtureKind::Doormat { .. }
                | FixtureKind::PantryMat
                | FixtureKind::IslandMat
                | FixtureKind::Runner => false,
                // Hung in the backdrop, under the whole sorted scene.
                FixtureKind::NoticeBoard { .. } | FixtureKind::NeonSign | FixtureKind::Clock => {
                    false
                }
                // Architecture, and the band it punches is not walkable.
                FixtureKind::Door => false,
                // They do paint over what stands behind them, but covering them
                // moves where the pet and the mascots rest: a look change, left
                // to its own decision.
                FixtureKind::CoatRack { .. }
                | FixtureKind::FilingCabinet(_)
                | FixtureKind::DeskChair(_)
                | FixtureKind::WaterCooler
                | FixtureKind::TrashBin => false,
            };
            covers && f.visual.contains(p)
        })
    }

    /// Would a figure standing at `p` cover whoever sits in a seat here, its feet
    /// nearer to the seat than half a figure on both axes? The mask can't say: a
    /// back-turned desk's chair is walkable.
    pub(crate) fn is_on_a_seat(&self, p: Point) -> bool {
        let desks = self
            .home_desks
            .iter()
            .map(|d| desk_walk_anchor_facing(d.at, d.facing, self.inner));
        let places = self
            .waypoints
            .iter()
            .filter_map(|w| seated_foot_cell(w.kind.furniture(), w.pos, self.inner));
        desks.chain(places).any(|seat| {
            p.x.abs_diff(seat.x) < CHARACTER_SPRITE_W / 2
                && p.y.abs_diff(seat.y) < CHARACTER_SPRITE_H / 2
        })
    }

    /// Whether an agent may stop at `p`: on floor its legs reach, off every seat.
    pub(crate) fn may_stop_at(&self, p: Point) -> bool {
        self.is_walkable(p.x, p.y) && self.reachable.reaches(p) && !self.is_on_a_seat(p)
    }

    /// The visible top window-wall band height in px: [`wall_band_h`] of this
    /// layout's margin, for the render sites that only hold the layout.
    pub(crate) fn wall_band_h(&self) -> u16 {
        wall_band_h(self.top_margin)
    }

    /// The bounds of meeting room `room_id` — the id IS the
    /// [`Self::meeting_rooms`] index.
    pub fn meeting_room_bounds(&self, room_id: usize) -> Option<Bounds> {
        self.meeting_rooms.get(room_id).map(|r| r.bounds)
    }

    /// Couch sprite centre (middle of the 3 seats) — `Some` iff the lounge
    /// vignette fits.
    #[cfg(test)]
    pub(crate) fn couch_sprite_center(&self) -> Option<Point> {
        self.lounge.as_ref().map(|l| l.couch_center)
    }

    /// The lounge floor lamp — `Some` iff the vignette fits.
    pub(crate) fn floor_lamp(&self) -> Option<Point> {
        self.lounge.as_ref().map(|l| l.floor_lamp)
    }

    /// The lounge side table — `Some` iff the vignette fits.
    #[cfg(test)]
    pub(crate) fn lounge_side_table(&self) -> Option<Point> {
        self.lounge.as_ref().map(|l| l.side_table)
    }

    /// The aquarium centre — `Some` only when the vignette fits AND the
    /// east-clearance gate against the elevator door passes.
    #[cfg(test)]
    pub(crate) fn fish_tank(&self) -> Option<Point> {
        self.lounge.as_ref().and_then(|l| l.fish_tank)
    }

    /// The pantry counter's size, or the `COMPACT_COUNTER` fallback
    /// when no pantry exists — `approach_cells` needs SOME size even on
    /// pantry-less floors, where it is never consulted.
    pub(crate) fn pantry_counter_size(&self) -> Size {
        self.pantry.map_or(COMPACT_COUNTER, |p| p.counter_size)
    }

    /// Where furniture `kind` at `pos` facing `facing` can be visited from
    /// ([`approach::approach_cells`]).
    pub(crate) fn approach_cells(
        &self,
        kind: Furniture,
        pos: Point,
        facing: Facing,
    ) -> impl Iterator<Item = Point> {
        let footing = approach::Footing {
            mask: &self.walkable,
            reachable: &self.reachable,
            pantry_counter_size: self.pantry_counter_size(),
        };
        approach::approach_cells(footing, kind, pos, facing)
    }

    /// Which of its [`Self::approach_cells`] an agent at `origin` visits
    /// furniture `kind` at `pos` by: the nearest, but one on a seat only where
    /// there is no other. A seat's own are all beside one.
    pub(crate) fn approach_point(
        &self,
        kind: Furniture,
        pos: Point,
        origin: Point,
        facing: Facing,
    ) -> Option<Point> {
        let stands = !furniture_def(kind).occupies_pos;
        self.approach_cells(kind, pos, facing).min_by_key(|&c| {
            (
                stands && self.is_on_a_seat(c),
                approach::squared_distance(c, origin),
            )
        })
    }
}

#[cfg(test)]
mod placement_sweep;
#[cfg(test)]
pub(crate) use placement_sweep::{SWEEP_INSETS, inset_viewport};
#[cfg(test)]
mod tests;
