//! The generative placement-invariant sweep over a sizes × seeds grid.
//!
//! The routability guards live HERE, on the same [`SWEEP_SIZES`] axis as the
//! placement ones, so the two can't disagree — they did, and the narrow band
//! was swept for placement but never for routability.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use super::decor::DESK_GROUND_H;
use super::mask::pantry_ground_rect;
use super::placement::{boxed, rects_overlap};
use super::*;

/// The sweep's size axis: the forced-single-pod widths (floored by
/// `MIN_LAYOUT_W`), the SHORT band the derived height floor opened (46-58
/// units = 24-30 rows, which the old hand-written floor refused sight-unseen), the
/// decor-vs-wall and Y-overflow corners, the golden and live wasm heroes' units,
/// and a spread wide enough that the appliance kinds appear.
const SWEEP_SIZES: &[(u16, u16)] = &[
    (super::compute::MIN_LAYOUT_W, super::compute::MIN_LAYOUT_H),
    (super::compute::MIN_LAYOUT_W, 60),
    (super::compute::MIN_LAYOUT_W + 2, 100),
    (super::compute::MIN_LAYOUT_W, 120),
    (64, 48),
    (80, 46),
    (96, 52),
    (120, 46),
    (160, 50),
    // The shortest office with a second pod row, cut to one desk row.
    (160, 88),
    (200, 46),
    (128, 56),
    (super::compute::MIN_LAYOUT_W + 1, 120),
    (super::compute::MIN_LAYOUT_W + 3, 70),
    (super::compute::MIN_LAYOUT_W + 4, 160),
    (59, 148),
    (64, 130),
    (96, 60),
    (96, 70),
    (96, 100),
    (96, 115),
    (117, 146),
    (120, 96),
    (128, 80),
    (128, 100),
    (150, 68),
    (160, 120),
    (192, 158),
    (200, 116),
    (231, 130),
    (240, 160),
    (320, 180),
];

/// Seeds swept per size: enough to reach every `FloorVariant` through its
/// hash, pinned by `the_sweep_reaches_every_floor_variant`.
pub(super) const SWEEP_SEEDS: std::ops::Range<u64> = 0..12;

/// `viewport`'s office at `seed`, at production fill (`max_desks: None`, the
/// densest desk grid — the strictest placement case).
fn swept_layout(viewport: Viewport, seed: u64) -> SceneLayout {
    // Every swept office is meant to sit above both floors, so a refusal means a
    // floor rose past a hand-pinned size and the sweep lost it SILENTLY.
    let l = SceneLayout::compute(viewport, None, seed).unwrap_or_else(|| {
        panic!(
            "{viewport:?} seed {seed}: a swept office fell under the floor ({}x{}) — the \
             sweep lost it",
            super::compute::MIN_LAYOUT_W,
            super::compute::MIN_LAYOUT_H
        )
    });
    // The dual of the refusal above: that one prices a refusal, this one an
    // acceptance, and an office with no desk passes every desk check vacuously.
    assert!(
        !l.home_desks.is_empty(),
        "{viewport:?} seed {seed}: a layout above the advertised minimum with no desk \
         to seat anyone"
    );
    l
}

/// The insets the inset sweeps lay each size out inside: each edge alone, all
/// four, and a set off the coarse routing grid and the half-block rows.
pub(crate) const SWEEP_INSETS: [Insets; 6] = [
    Insets {
        top: 6,
        right: 0,
        bottom: 0,
        left: 0,
    },
    Insets {
        top: 0,
        right: 6,
        bottom: 0,
        left: 0,
    },
    Insets {
        top: 0,
        right: 0,
        bottom: 6,
        left: 0,
    },
    Insets {
        top: 0,
        right: 0,
        bottom: 0,
        left: 6,
    },
    Insets {
        top: 6,
        right: 6,
        bottom: 6,
        left: 6,
    },
    Insets {
        top: 7,
        right: 3,
        bottom: 5,
        left: 9,
    },
];

/// The viewport whose `insets` leave a `w`×`h` area inside them.
pub(crate) fn inset_viewport(w: u16, h: u16, insets: Insets) -> Viewport {
    Viewport {
        size: Size {
            w: w + insets.left + insets.right,
            h: h + insets.top + insets.bottom,
        },
        insets,
    }
}

/// `SWEEP_SIZES` × [`SWEEP_SEEDS`] × [`SWEEP_INSETS`], each size the area
/// left inside the insets, with the seed it lays out at.
fn inset_offices() -> impl Iterator<Item = (Viewport, u64)> {
    SWEEP_SIZES.iter().flat_map(|&(w, h)| {
        SWEEP_SEEDS.flat_map(move |seed| {
            SWEEP_INSETS.map(move |insets| (inset_viewport(w, h, insets), seed))
        })
    })
}

/// Records a check's violations under its function's name. The call runs before
/// the record, so it may borrow `found`; `check => violations` records a
/// sweep-wide verdict on that check.
macro_rules! check {
    ($found:expr, $check:ident($($arg:expr),* $(,)?)) => {{
        let violations = $check($($arg),*);
        $found.record(stringify!($check), violations)
    }};
    ($found:expr, $check:ident => $violations:expr) => {{
        let _ = $check;
        $found.record(stringify!($check), $violations)
    }};
}

/// [`SWEEP_SEEDS`] and the seeds a running app lays out
/// (`floor::floor_seed(0..MAX_FLOORS)`), which `SWEEP_SEEDS` meets at seed 0
/// alone, so a check swept on `SWEEP_SEEDS` alone visits only the first floor
/// a user sees.
fn bare_seeds() -> BTreeSet<u64> {
    SWEEP_SEEDS
        .chain((0..crate::floor::MAX_FLOORS).map(crate::floor::floor_seed))
        .collect()
}

/// Every office the sweep reaches holds each invariant checked on it, and the
/// failure names every one that breaks. Its offices are each [`SWEEP_SIZES`]
/// size bare at [`bare_seeds`], and at `SWEEP_SEEDS` inside each of
/// [`SWEEP_INSETS`].
/// One test lays each out once for the checks it runs: nextest runs each test
/// in its own process (<https://nexte.st/docs/design/why-process-per-test/>),
/// where a check of its own would lay every office out again. The route checks
/// inside insets lay theirs out in [`the_route_sweeps_hold_inside_insets`],
/// which outlasts its own budget instrumented.
#[test]
fn every_swept_office_holds_its_invariants() {
    let seeds = bare_seeds();
    let offices: Vec<(u16, u16, u64)> = SWEEP_SIZES
        .iter()
        .flat_map(|&(w, h)| seeds.iter().map(move |&seed| (w, h, seed)))
        .collect();
    // One thread: instrumented for coverage, the sweep ran slower split across
    // threads than on one.
    let mut found = offices
        .iter()
        .map(|&(w, h, seed)| check_offices_of(w, h, seed))
        .fold(Found::default(), Found::absorb);
    check!(
        found,
        every_kind_is_placed_somewhere_in_the_sweep(&found.kinds)
    );
    // Fewer sprites probed than this, and the opacity check passes on offices
    // the sweep stopped reaching.
    const MIN_PROBED_SPRITES: u32 = 1000;
    let probed = found.sprites_probed;
    if probed < MIN_PROBED_SPRITES {
        check!(
            found,
            the_visual_clearance_predicate_agrees_with_the_sweep =>
                [format!("the sweep must reach pieces, saw {probed}")]
        );
    }
    if found.floors_compared == 0 {
        check!(
            found,
            an_office_inside_insets_lays_out_the_canvas_floor =>
                ["no inset office was compared floor for floor".to_owned()]
        );
    }
    found.assert_none();
}

/// Each invariant's violations by its name, and what the sweep-wide checks
/// read: the kinds placed, the sprites probed and the floors compared.
#[derive(Default)]
struct Found {
    violations: BTreeMap<&'static str, Vec<String>>,
    kinds: BTreeSet<String>,
    sprites_probed: u32,
    floors_compared: usize,
}

impl Found {
    fn record(&mut self, invariant: &'static str, violations: impl IntoIterator<Item = String>) {
        self.violations
            .entry(invariant)
            .or_default()
            .extend(violations);
    }

    fn absorb(mut self, other: Found) -> Found {
        for (invariant, violations) in other.violations {
            self.record(invariant, violations);
        }
        self.kinds.extend(other.kinds);
        self.sprites_probed += other.sprites_probed;
        self.floors_compared += other.floors_compared;
        self
    }

    /// These, found in an office inside `insets`.
    fn inside(mut self, insets: Insets) -> Self {
        for violation in self.violations.values_mut().flatten() {
            *violation = named_inside(insets, violation);
        }
        self
    }

    fn assert_none(self) {
        let broken: Vec<String> = self
            .violations
            .iter()
            .filter(|(_, violations)| !violations.is_empty())
            .map(|(invariant, violations)| report(invariant, violations))
            .collect();
        assert!(broken.is_empty(), "{}", broken.join("\n\n"));
    }
}

/// `violation` with the `insets` of its office, which its size and seed alone
/// don't name.
fn named_inside(insets: Insets, violation: &str) -> String {
    format!("inside {insets:?}: {violation}")
}

fn check_offices_of(w: u16, h: u16, seed: u64) -> Found {
    let mut found = Found::default();
    let bare = swept_layout(Viewport::full(w, h), seed);
    check_every_office(&mut found, w, h, seed, &bare);
    check!(
        found,
        no_route_around_a_wall_corner_cuts_through_it(w, h, seed, &bare)
    );
    check!(
        found,
        the_spawn_threshold_stands_on_the_floor_not_the_wall_apron(w, h, seed, &bare)
    );
    check!(
        found,
        every_home_desk_approach_is_routable_from_the_door(w, h, seed, &bare)
    );
    check!(found, walkable_is_one_connected_region(w, h, seed, &bare));
    if !SWEEP_SEEDS.contains(&seed) {
        return found;
    }
    check_the_swept_seeds(&mut found, w, h, seed, &bare);
    check!(
        found,
        every_wander_destination_is_routable_from_its_desk(w, h, seed, &bare)
    );
    found.kinds.extend(placed_kinds(&bare));
    let mut canvases = HashMap::from([(Viewport::full(w, h), bare)]);
    for insets in SWEEP_INSETS {
        let mut inside = Found::default();
        let viewport = inset_viewport(w, h, insets);
        let l = swept_layout(viewport, seed);
        let Size { w, h } = viewport.size;
        check_every_office(&mut inside, w, h, seed, &l);
        check_the_swept_seeds(&mut inside, w, h, seed, &l);
        check!(inside, nothing_is_placed_under_an_inset(viewport, seed, &l));
        check!(
            inside,
            an_office_inside_insets_lays_out_the_canvas_floor(
                viewport,
                seed,
                &l,
                &mut canvases,
                &mut inside.floors_compared,
            )
        );
        found = found.absorb(inside.inside(insets));
    }
    found
}

/// The checks every swept office holds, the production floors' included.
fn check_every_office(found: &mut Found, w: u16, h: u16, seed: u64, l: &SceneLayout) {
    check!(found, every_office_shows_each_holiday(w, h, seed, l));
    check!(
        found,
        back_turned_desks_face_a_partner_across_the_pod_gap(w, h, seed, l)
    );
    check!(
        found,
        free_standing_furniture_never_stands_inside_a_pod(w, h, seed, l)
    );
    check!(
        found,
        the_whiteboard_lands_whenever_an_inter_pod_aisle_exists(w, h, seed, l)
    );
    check!(
        found,
        the_whiteboard_hides_no_desk_and_stands_clear_of_the_walls_and_its_twin(w, h, seed, l)
    );
    check!(
        found,
        each_appliance_lands_wherever_its_aisle_fits(w, h, seed, l)
    );
    check!(
        found,
        every_desk_has_a_way_to_each_stand_beside_piece_off_the_seats(w, h, seed, l)
    );
    check!(
        found,
        every_seat_is_entered_from_the_floor_beside_it(w, h, seed, l)
    );
}

/// The checks the offices at a [`SWEEP_SEEDS`] seed hold, bare and inset.
fn check_the_swept_seeds(found: &mut Found, w: u16, h: u16, seed: u64, l: &SceneLayout) {
    let pieces = pieces(l);
    check!(
        found,
        every_piece_stays_inside_the_buffer(w, h, seed, l, &pieces)
    );
    check!(
        found,
        every_piece_ground_stays_in_its_container(w, h, seed, l, &pieces)
    );
    check!(
        found,
        every_piece_ground_is_blocked_in_the_mask(w, h, seed, l, &pieces)
    );
    check!(found, every_rug_lies_whole_on_the_floor(w, h, seed, l));
    check!(found, no_two_furniture_grounds_overlap(w, h, seed, &pieces));
    check!(
        found,
        no_furniture_ground_overlaps_a_wall(w, h, seed, l, &pieces)
    );
    check!(
        found,
        no_walkable_hole_where_a_vertical_wall_meets_a_horizontal_one(w, h, seed, l)
    );
    check!(found, every_meeting_slot_sits_in_its_room(w, h, seed, l));
    check!(
        found,
        scatter_plants_keep_obstacle_clearance_and_survive_by_sliding(w, h, seed, l)
    );
    check!(
        found,
        the_visual_clearance_predicate_agrees_with_the_sweep(
            w,
            h,
            seed,
            l,
            &pieces,
            &mut found.sprites_probed,
        )
    );
    check!(
        found,
        no_cell_of_the_north_wall_band_is_walkable(w, h, seed, l)
    );
}

/// Every swept office, on each seed a user's floors lay out with, shows some
/// stand-in of each holiday: a holiday standing in only for pieces an office
/// lacks would pass it by unseen.
fn every_office_shows_each_holiday(w: u16, h: u16, seed: u64, l: &SceneLayout) -> Vec<String> {
    crate::holiday::Occasion::of_each_holiday()
        .filter(|occasion| {
            !l.fixtures()
                .filter_map(|f| f.kind.occasion_piece())
                .any(|p| occasion.art(p) != p)
        })
        .map(|occasion| format!("{w}x{h} seed {seed} shows nothing of {occasion:?}"))
        .collect()
}

/// Which Bounds a piece's rect must stay inside — one honest container per
/// piece, NOT one rule for all.
#[derive(Clone, Copy, Debug)]
enum Container {
    Band,
    Aisle,
    MeetingRoom(usize),
    Pantry,
    /// The carpet apron at the wall base — the straddling wall decor's ground
    /// strip.
    WallApron,
    WallBand,
}

struct Piece {
    label: String,
    /// `None` = the piece stamps no obstacle of its own (wall-hung decor).
    ground: Option<(Point, Size)>,
    visual: (Point, Size),
    /// For `Pivot::Center` pieces: the unclamped center + visual size, to catch
    /// a west/north spill that `anchored_top_left`'s `saturating_sub` silently
    /// clamps to 0 (a centered piece "fits" iff `pos >= visual/2` per axis).
    center_fit: Option<(Point, Size)>,
    container: Container,
    /// Also require the VISUAL box inside the container: the pod-decor sites
    /// SKIP a slot whose whole sprite wouldn't fit the band, and that skip is
    /// part of the contract, not just the ground.
    visual_in_container: bool,
    /// Whether [`SceneLayout::is_visually_clear`] keeps rests out from under it.
    opaque: bool,
    /// Pieces sharing a group id are ONE physical cluster, exempt from the
    /// pairwise-overlap invariant WITHIN the group. The harness's one exemption
    /// with no compile tooth: a NEW id needs a WHY at the declaration naming the
    /// authored composition AND a golden pinning the cluster's internal
    /// geometry — never a way to silence a real overlap finding.
    overlap_group: Option<u8>,
}

impl Piece {
    fn table(
        label: String,
        pivot: Pivot,
        pos: Point,
        kind: Furniture,
        container: Container,
        overlap_group: Option<u8>,
    ) -> Piece {
        let def = furniture_def(kind);
        let vis_tl = anchored_top_left(pivot, pos, def.visual.w, def.visual.h);
        Piece {
            label,
            ground: def.ground_rect(pivot, pos),
            visual: (vis_tl, def.visual),
            center_fit: matches!(pivot, Pivot::Center).then_some((pos, def.visual)),
            container,
            visual_in_container: false,
            opaque: true,
            overlap_group,
        }
    }
}

/// Enumerate EVERY placed piece of a layout, with rects from the SAME
/// `mask::ground_rect` / `pantry_ground_rect` / `coat_rack_ground_at` the walkable mask stamps — the
/// sweep can never drift from the collision truth. It maps the roster
/// exhaustively, so a new fixture kind fails compilation here until it is
/// swept, or skipped with the WHY beside it.
fn pieces(l: &SceneLayout) -> Vec<Piece> {
    let mut out = Vec::new();
    for f in l.fixtures() {
        match f.kind {
            FixtureKind::Desk(i) => out.push(Piece::table(
                format!("desk[{}]", i.0),
                Pivot::TopLeft,
                l.home_desks[i.0].at,
                Furniture::Desk,
                Container::Band,
                None,
            )),
            FixtureKind::Pod { item, kind } => {
                let mut piece = Piece::table(
                    format!("pod_decor[{item}] {kind:?}"),
                    Pivot::Center,
                    l.pod_decor[item].pos,
                    kind.furniture(),
                    Container::Band,
                    None,
                );
                piece.visual_in_container = true;
                out.push(piece);
            }
            // Per-ITEM container, picked by POSITION: a plant that `settle_plant`
            // moved beside a corner appliance adopts the blocker's AISLE row.
            FixtureKind::Plant { item, kind } => {
                let pos = l.plants[item].pos;
                let in_meeting = l.meeting_room_bounds(0).is_some_and(|mr| mr.contains(pos));
                let container = if in_meeting {
                    Container::MeetingRoom(0)
                } else if l.cubicle_aisle.contains(pos) {
                    Container::Aisle
                } else {
                    Container::Band
                };
                out.push(Piece::table(
                    format!("plant[{item}] {kind:?}"),
                    Pivot::Center,
                    pos,
                    kind.furniture(),
                    container,
                    None,
                ));
            }
            FixtureKind::Wall { item, kind } => {
                let container = match kind {
                    // Free-standing floor furniture despite living in the
                    // wall_decor vec: the container is keyed on the KIND.
                    WallDecor::Whiteboard => Container::Band,
                    // Straddlers: tall sprite on the wall, shallow ground strip
                    // on the carpet apron at the wall base.
                    WallDecor::Bookshelf | WallDecor::MeetingScreen => Container::WallApron,
                    WallDecor::ExitSign | WallDecor::BulletinBoard => Container::WallBand,
                };
                out.push(Piece::table(
                    format!("wall_decor[{item}] {kind:?}"),
                    Pivot::TopLeft,
                    l.wall_decor[item].pos,
                    kind.furniture(),
                    container,
                    None,
                ));
            }
            FixtureKind::Station { waypoint, station } => {
                let wp = l.waypoints[waypoint];
                let label = format!("waypoint[{waypoint}] {station:?}");
                out.push(match station {
                    // Runtime-sized via `pantry_ground_rect` — the table row is
                    // empty ON PURPOSE.
                    Station::PantryCounter => {
                        let counter = l.pantry_counter_size();
                        Piece {
                            label,
                            ground: Some(pantry_ground_rect(wp.pos, counter)),
                            visual: (
                                anchored_top_left(Pivot::Center, wp.pos, counter.w, counter.h),
                                counter,
                            ),
                            center_fit: Some((wp.pos, counter)),
                            container: Container::Pantry,
                            visual_in_container: false,
                            opaque: true,
                            overlap_group: None,
                        }
                    }
                    Station::VendingMachine | Station::Printer => Piece::table(
                        label,
                        Pivot::Center,
                        wp.pos,
                        wp.kind.furniture(),
                        Container::Aisle,
                        None,
                    ),
                    Station::SnackShelf => Piece::table(
                        label,
                        Pivot::Center,
                        wp.pos,
                        wp.kind.furniture(),
                        Container::Pantry,
                        None,
                    ),
                });
            }
            // Each seat stamps its own body and their union IS the couch's
            // blocked ground, so model the seats — the one sprite under-models it.
            FixtureKind::LoungeCouch => {
                for (i, wp) in l.waypoints.iter().enumerate() {
                    if wp.kind == WaypointKind::Couch {
                        out.push(Piece::table(
                            format!("waypoint[{i}] Couch seat"),
                            Pivot::Center,
                            wp.pos,
                            Furniture::Couch,
                            Container::Band,
                            Some(LOUNGE_GROUP),
                        ));
                    }
                }
            }
            FixtureKind::MeetingSofa { room, seat, .. } => {
                if let Some(trio) = l.meeting_rooms[room].trio {
                    out.push(Piece::table(
                        format!("meeting[{room}].sofa[{seat}]"),
                        Pivot::Center,
                        trio.sofas[seat],
                        Furniture::MeetingSofaBody,
                        Container::MeetingRoom(room),
                        None,
                    ));
                }
            }
            FixtureKind::MeetingTable { room } => {
                if let Some(trio) = l.meeting_rooms[room].trio {
                    out.push(Piece::table(
                        format!("meeting[{room}].table"),
                        Pivot::Center,
                        trio.table,
                        Furniture::MeetingTable,
                        Container::MeetingRoom(room),
                        None,
                    ));
                }
            }
            FixtureKind::FloorLamp => {
                out.extend(
                    l.floor_lamp()
                        .map(|p| lounge_piece("floor_lamp", p, Furniture::FloorLamp)),
                );
            }
            FixtureKind::SideTable => out.extend(
                l.lounge_side_table()
                    .map(|p| lounge_piece("lounge_side_table", p, Furniture::LoungeSideTable)),
            ),
            FixtureKind::FishTank => {
                out.extend(
                    l.fish_tank()
                        .map(|p| lounge_piece("fish_tank", p, Furniture::FishTank)),
                );
            }
            FixtureKind::KitchenIsland => {
                if let Some(island) = l.pantry.and_then(|p| p.kitchen_island) {
                    out.push(Piece::table(
                        "kitchen_island".into(),
                        Pivot::Center,
                        island,
                        Furniture::KitchenIsland,
                        Container::Pantry,
                        None,
                    ));
                }
            }
            // No obstacle of its own; containment is the pos-in-room check in
            // `every_meeting_slot_sits_in_its_room`.
            FixtureKind::MeetingChair { .. } => {}
            // Stamp no ground: they ride their desk, placed off it by a fixed
            // offset.
            FixtureKind::FilingCabinet(_) | FixtureKind::DeskChair(_) => {}
            // Flat on the floor: nothing to overlap.
            FixtureKind::MeetingRug { .. }
            | FixtureKind::LoungeRug
            | FixtureKind::Doormat { .. }
            | FixtureKind::PantryMat
            | FixtureKind::IslandMat
            | FixtureKind::Runner => {}
            FixtureKind::CoatRack { room } => {
                let v = f.visual;
                out.push(Piece {
                    label: format!("coat_rack[{room}]"),
                    ground: Some(coat_rack_ground_at(f.at)),
                    visual: (
                        Point { x: v.x, y: v.y },
                        Size {
                            w: v.width,
                            h: v.height,
                        },
                    ),
                    center_fit: None,
                    container: Container::MeetingRoom(room),
                    visual_in_container: false,
                    opaque: false,
                    overlap_group: None,
                });
            }
            // Placed by their room's own rect rules, stamping no ground.
            FixtureKind::NoticeBoard { .. } | FixtureKind::WaterCooler | FixtureKind::TrashBin => {}
            // Architecture, not furniture: the door PUNCHES walkability through
            // the band, and its threshold is a walkable POINT the connectivity
            // guards assert.
            FixtureKind::Door => {}
            // On the wall band, above every floor.
            FixtureKind::NeonSign | FixtureKind::Clock => {}
        }
    }
    out
}

/// ONE authored cluster: the table tucks against the couch's west armrest and
/// the lamp hugs its east side BY DESIGN, so they share an overlap group and
/// the goldens — not the overlap invariant — pin their internal geometry.
const LOUNGE_GROUP: u8 = 2;

fn lounge_piece(label: &str, pos: Point, row: Furniture) -> Piece {
    Piece::table(
        label.into(),
        Pivot::Center,
        pos,
        row,
        Container::Band,
        Some(LOUNGE_GROUP),
    )
}

fn rect_in_bounds(tl: Point, sz: Size, b: Bounds) -> bool {
    tl.x >= b.x && tl.y >= b.y && tl.x + sz.w <= b.x + b.width && tl.y + sz.h <= b.y + b.height
}

/// Resolve a piece's container to concrete Bounds. `None` = the container
/// doesn't exist for this layout, itself a failure: a piece can't be placed in
/// a room the floor doesn't have.
fn container_bounds(l: &SceneLayout, c: Container) -> Option<Bounds> {
    match c {
        Container::Band => Some(l.cubicle_band),
        Container::Aisle => Some(l.cubicle_aisle),
        Container::MeetingRoom(i) => l.meeting_room_bounds(i),
        Container::Pantry => l.pantry.map(|p| p.bounds),
        Container::WallApron => Some(Bounds {
            x: 0,
            y: l.wall_band_h(),
            width: l.buf_w,
            height: l.top_margin - l.wall_band_h(),
        }),
        Container::WallBand => Some(Bounds {
            x: 0,
            y: 0,
            width: l.buf_w,
            height: l.top_margin,
        }),
    }
}

/// Cap on the reported violations: the invariants collect across the WHOLE
/// sweep and fail once, because a fail-fast assert reports only the first cell
/// and hides the pattern (one bug and a systemic clamp miss look identical).
const MAX_REPORTED: usize = 25;

fn report(what: &str, violations: &[String]) -> String {
    format!(
        "{} {what} violations across the sweep (first {}):\n{}",
        violations.len(),
        violations.len().min(MAX_REPORTED),
        violations[..violations.len().min(MAX_REPORTED)].join("\n")
    )
}

fn assert_no_violations(what: &str, violations: Vec<String>) {
    assert!(violations.is_empty(), "{}", report(what, &violations));
}

/// [`assert_no_violations`] of what `check` finds on each of `floors`, split
/// across the cores. A sweep that calls this is named in .config/nextest.toml,
/// whose `threads-required` reserves them for it.
fn assert_no_violations_across_cores<T: Sync>(
    what: &str,
    floors: &[T],
    check: impl Fn(&T) -> Vec<String> + Sync,
) {
    let found = crate::par::map(floors, crate::par::cores(), check);
    assert_no_violations(what, found.into_iter().flatten().collect());
}

fn every_piece_stays_inside_the_buffer(
    w: u16,
    h: u16,
    seed: u64,
    l: &SceneLayout,
    pieces: &[Piece],
) -> Vec<String> {
    let mut v = Vec::new();
    let buffer = Bounds {
        x: 0,
        y: 0,
        width: l.buf_w,
        height: l.buf_h,
    };
    for p in pieces {
        for (what, rect) in [("ground", p.ground), ("visual", Some(p.visual))] {
            if let Some((tl, sz)) = rect
                && !rect_in_bounds(tl, sz, buffer)
            {
                v.push(format!(
                    "{w}x{h} seed {seed}: {} {what} {tl:?}+{sz:?} leaves the buffer",
                    p.label
                ));
            }
        }
        if let Some((pos, vis)) = p.center_fit
            && (pos.x < vis.w / 2 || pos.y < vis.h / 2)
        {
            v.push(format!(
                "{w}x{h} seed {seed}: {} centered at {pos:?} spills its {vis:?} \
                 visual west/north (silently clamped by saturating_sub)",
                p.label
            ));
        }
    }
    v
}

fn every_piece_ground_stays_in_its_container(
    w: u16,
    h: u16,
    seed: u64,
    l: &SceneLayout,
    pieces: &[Piece],
) -> Vec<String> {
    let mut v = Vec::new();
    for p in pieces {
        let Some(b) = container_bounds(l, p.container) else {
            if p.ground.is_some() {
                v.push(format!(
                    "{w}x{h} seed {seed}: {} placed but its container {:?} doesn't exist",
                    p.label, p.container
                ));
            }
            continue;
        };
        if let Some((tl, sz)) = p.ground
            && !rect_in_bounds(tl, sz, b)
        {
            v.push(format!(
                "{w}x{h} seed {seed}: {} ground {tl:?}+{sz:?} leaves its {:?} {b:?}",
                p.label, p.container
            ));
        }
        if p.visual_in_container {
            let (tl, sz) = p.visual;
            if !rect_in_bounds(tl, sz, b) {
                v.push(format!(
                    "{w}x{h} seed {seed}: {} visual {tl:?}+{sz:?} leaves its {:?} {b:?}",
                    p.label, p.container
                ));
            }
        }
    }
    v
}

fn every_piece_ground_is_blocked_in_the_mask(
    w: u16,
    h: u16,
    seed: u64,
    l: &SceneLayout,
    pieces: &[Piece],
) -> Vec<String> {
    let mut v = Vec::new();
    for p in pieces {
        let Some((tl, sz)) = p.ground else { continue };
        let (cx, cy) = (tl.x + sz.w / 2, tl.y + sz.h / 2);
        if l.walkable.is_walkable(cx, cy) {
            v.push(format!(
                "{w}x{h} seed {seed}: {} ground centre ({cx},{cy}) is WALKABLE — missing \
                 mask stamp",
                p.label
            ));
        }
    }
    v
}

fn every_rug_lies_whole_on_the_floor(w: u16, h: u16, seed: u64, l: &SceneLayout) -> Vec<String> {
    let rugs = l.fixtures().filter_map(|f| {
        matches!(
            f.kind,
            FixtureKind::MeetingRug { .. } | FixtureKind::LoungeRug
        )
        .then_some(f.visual)
    });
    let mut v = Vec::new();
    for rug in rugs {
        let on_floor = rug.x > 0
            && rug.y >= l.wall_band_h()
            && rug.x + rug.width <= l.buf_w
            && rug.y + rug.height <= l.buf_h;
        if !on_floor {
            v.push(format!("{w}x{h} seed {seed}: rug {rug:?} leaves the floor"));
        }
    }
    v
}

/// Only the BLOCKED grounds: sprite overhangs may overlap freely — that is
/// occlusion, not placement.
fn no_two_furniture_grounds_overlap(w: u16, h: u16, seed: u64, pieces: &[Piece]) -> Vec<String> {
    let mut v = Vec::new();
    let ps: Vec<&Piece> = pieces.iter().filter(|p| p.ground.is_some()).collect();
    for i in 0..ps.len() {
        for j in i + 1..ps.len() {
            let (a, b) = (ps[i], ps[j]);
            if a.overlap_group.is_some() && a.overlap_group == b.overlap_group {
                continue;
            }
            if rects_overlap(a.ground.unwrap(), b.ground.unwrap()) {
                v.push(format!(
                    "{w}x{h} seed {seed}: {} {:?} overlaps {} {:?}",
                    a.label,
                    a.ground.unwrap(),
                    b.label,
                    b.ground.unwrap()
                ));
            }
        }
    }
    v
}

/// UNPADDED grounds only — a padded rect legitimately touches a wall, because
/// the pad is routing slack.
fn no_furniture_ground_overlaps_a_wall(
    w: u16,
    h: u16,
    seed: u64,
    l: &SceneLayout,
    pieces: &[Piece],
) -> Vec<String> {
    let mut v = Vec::new();
    let walls: Vec<(Point, Size)> = l.wall_pieces.iter().map(|p| p.footprint()).collect();
    for p in pieces {
        let Some(g) = p.ground else { continue };
        for &wrect in &walls {
            if rects_overlap(g, wrect) {
                v.push(format!(
                    "{w}x{h} seed {seed}: {} ground {g:?} overlaps wall {wrect:?}",
                    p.label
                ));
            }
        }
    }
    v
}

/// Half-width, in px, of the box probed around each wall-footprint corner for
/// route endpoints: wide enough that a pair straddles the corner along both of
/// its arms, where a diagonal coarse step cuts it.
const CORNER_PROBE_RADIUS: i32 = 6;

/// Probe spacing inside that box. Not a divisor of `COARSE_CELL_SIZE`, so the
/// probes land on every offset within a routing cell.
const CORNER_PROBE_STEP: usize = 3;

/// The open pixels, on walkable routing cells, probed around each corner of
/// each wall footprint: one list per corner.
fn wall_corner_probes(l: &SceneLayout) -> Vec<Vec<Point>> {
    let mut corners = Vec::new();
    for piece in &l.wall_pieces {
        let (at, sz) = piece.footprint();
        let (x0, y0) = (i32::from(at.x) - 1, i32::from(at.y) - 1);
        let (x1, y1) = (i32::from(at.x + sz.w), i32::from(at.y + sz.h));
        for (cx, cy) in [(x0, y0), (x1, y0), (x0, y1), (x1, y1)] {
            let span = (-CORNER_PROBE_RADIUS..=CORNER_PROBE_RADIUS).step_by(CORNER_PROBE_STEP);
            let probes = span
                .clone()
                .flat_map(|dy| span.clone().map(move |dx| (cx + dx, cy + dy)))
                .filter_map(|(x, y)| {
                    Some(Point {
                        x: u16::try_from(x).ok()?,
                        y: u16::try_from(y).ok()?,
                    })
                })
                .filter(|&p| {
                    l.walkable.is_walkable(p.x, p.y)
                        && crate::pathfind::point_in_walkable_cell(&l.walkable, p)
                        && wall_at(l, p).is_none()
                })
                .collect();
            corners.push(probes);
        }
    }
    corners
}

/// The wall piece whose footprint holds `p`, if any.
fn wall_at(l: &SceneLayout, p: Point) -> Option<WallPiece> {
    l.wall_pieces.iter().copied().find(|w| {
        let (at, sz) = w.footprint();
        (at.x..at.x + sz.w).contains(&p.x) && (at.y..at.y + sz.h).contains(&p.y)
    })
}

/// The first pixel a walker passes on `path` that stands inside a wall, with
/// that wall.
fn route_through_wall(l: &SceneLayout, path: &[Point]) -> Option<(Point, WallPiece)> {
    path.windows(2)
        .flat_map(|segment| crate::physics::segment_pixels(segment[0], segment[1]))
        .find_map(|p| wall_at(l, p).map(|w| (p, w)))
}

/// No route between two open pixels around a wall's corner passes through a
/// wall. The production legs carry the same check in
/// [`every_home_desk_approach_is_routable_from_the_door`] and
/// [`every_wander_destination_is_routable_from_its_desk`].
fn no_route_around_a_wall_corner_cuts_through_it(
    w: u16,
    h: u16,
    seed: u64,
    l: &SceneLayout,
) -> Vec<String> {
    use crate::pathfind::find_path;
    let mut v = Vec::new();
    for probes in wall_corner_probes(l) {
        for (i, &from) in probes.iter().enumerate() {
            for &to in &probes[i + 1..] {
                let Some(path) = find_path(&l.walkable, None, from, to, to) else {
                    continue;
                };
                if let Some((p, wall)) = route_through_wall(l, &path) {
                    v.push(format!(
                        "{w}x{h} seed {seed}: {from:?}->{to:?} passes {p:?} inside {:?}",
                        wall.footprint()
                    ));
                }
            }
        }
    }
    v
}

/// The short floors, where the wall band leaves the door's stubs and posts
/// beside the routing cells the band's one pod row narrows: every height from
/// the floor to [`WALL_SCAN_TOP_H`] across the widths, on the floors a user
/// sees. The discrete [`SWEEP_SIZES`] grid reaches this band at one width.
#[test]
#[cfg_attr(
    coverage,
    ignore = "an exhaustive sweep outlasts its budget instrumented; `just hack` runs it on every PR"
)]
fn no_route_on_a_short_floor_passes_through_a_wall() {
    let floors: Vec<(u16, u16, u64)> = (super::compute::MIN_LAYOUT_H..=WALL_SCAN_TOP_H)
        .flat_map(|h| {
            (super::compute::MIN_LAYOUT_W..=WALL_SCAN_RIGHT_W)
                .step_by(WALL_SCAN_W_STEP)
                .flat_map(move |w| {
                    (0..crate::floor::MAX_FLOORS).map(move |f| (w, h, crate::floor::floor_seed(f)))
                })
        })
        .collect();
    let check = |&(w, h, seed): &(u16, u16, u64)| {
        let l = swept_layout(Viewport::full(w, h), seed);
        let mut v = no_route_around_a_wall_corner_cuts_through_it(w, h, seed, &l);
        v.extend(wander_legs(&l).into_iter().filter_map(|leg| {
            let (p, wall) = route_through_wall(&l, leg.path.as_ref()?)?;
            Some(format!(
                "{w}x{h} seed {seed}: {leg} passes {p:?} inside {:?}",
                wall.footprint()
            ))
        }));
        v
    };
    assert_no_violations_across_cores("short-floor-route-through-wall", &floors, check);
}

/// The tallest floor [`no_route_on_a_short_floor_passes_through_a_wall`]
/// scans: the band where a door's post and stubs crossed routes reached 63.
const WALL_SCAN_TOP_H: u16 = 64;
/// The widest floor that scan lays out.
const WALL_SCAN_RIGHT_W: u16 = 240;
/// That scan's width step, prime to the routing cell so each width shifts the
/// walls against the grid.
const WALL_SCAN_W_STEP: usize = 23;

/// Walkable cells NOT reachable from `seed` by 4-connected flood (a sealed
/// pocket). Empty when every walkable cell is reachable, or when `seed` itself
/// is blocked: a blocked seed can't judge connectivity.
fn unreachable_walkable_cells(mask: &WalkableMask, seed: Point) -> Vec<Point> {
    let (w, h) = (mask.width(), mask.height());
    if !mask.is_walkable(seed.x, seed.y) {
        return Vec::new();
    }
    let idx = |x: u16, y: u16| y as usize * w as usize + x as usize;
    let mut seen = vec![false; w as usize * h as usize];
    let mut stack = vec![seed];
    seen[idx(seed.x, seed.y)] = true;
    while let Some(p) = stack.pop() {
        for (dx, dy) in [(0i32, -1i32), (0, 1), (-1, 0), (1, 0)] {
            let (nx, ny) = (i32::from(p.x) + dx, i32::from(p.y) + dy);
            if nx < 0 || ny < 0 || nx >= i32::from(w) || ny >= i32::from(h) {
                continue;
            }
            let (nx, ny) = (nx as u16, ny as u16);
            if !seen[idx(nx, ny)] && mask.is_walkable(nx, ny) {
                seen[idx(nx, ny)] = true;
                stack.push(Point { x: nx, y: ny });
            }
        }
    }
    (0..h)
        .flat_map(|y| (0..w).map(move |x| Point { x, y }))
        .filter(|p| mask.is_walkable(p.x, p.y) && !seen[idx(p.x, p.y)])
        .collect()
}

/// The door threshold is walkable AND every walkable pixel is reachable from it
/// (4-connected). The threshold-walkable check is SEPARATE:
/// `unreachable_walkable_cells` returns empty on a BLOCKED seed, so without it a
/// sealed threshold passes vacuously.
fn walkable_is_one_connected_region(w: u16, h: u16, seed: u64, l: &SceneLayout) -> Vec<String> {
    let mut v = Vec::new();
    let start = l.door_threshold;
    if !l.walkable.is_walkable(start.x, start.y) {
        v.push(format!(
            "{w}x{h} seed {seed}: door threshold {start:?} is not walkable"
        ));
    }
    let pocket = unreachable_walkable_cells(&l.walkable, start);
    if !pocket.is_empty() {
        v.push(format!(
            "{w}x{h} seed {seed}: {} walkable px unreachable from the door (a sealed \
             pocket), e.g. {:?}",
            pocket.len(),
            pocket.first()
        ));
    }
    v
}

/// Deliberately a one-sided bound on `top_margin`, not `assert_eq!` against the
/// spawn formula, which would pin nothing. Walkability is NOT the discriminator
/// and a routability sweep is blind here: `find_path` and `ReachSet::from_mask`
/// both SNAP a displaced seed back into the component, so every routing check
/// still passes with the spawn north of the floor line — only this one fails.
fn the_spawn_threshold_stands_on_the_floor_not_the_wall_apron(
    w: u16,
    h: u16,
    seed: u64,
    l: &SceneLayout,
) -> Vec<String> {
    let dt = l.door_threshold;
    if dt.y >= l.top_margin {
        return Vec::new();
    }
    vec![format!(
        "{w}x{h} seed {seed}: spawn {dt:?} sits on the wall apron (rows {}..{}) \
         instead of open floor — an entering character starts inside the strip \
         the straddling wall decor stamps its ground into",
        l.wall_band_h(),
        l.top_margin
    )]
}

/// Without a way to it a piece that is stood beside is one nobody ever visits, since
/// whoever is drawn there ambles instead ([`crate::pose::resolve_wander_target`]).
fn every_desk_has_a_way_to_each_stand_beside_piece_off_the_seats(
    w: u16,
    h: u16,
    seed: u64,
    l: &SceneLayout,
) -> Vec<String> {
    let mut v = Vec::new();
    for wp in &l.waypoints {
        let furniture = wp.kind.furniture();
        if super::furniture_def(furniture).occupies_pos {
            continue;
        }
        for desk in &l.home_desks {
            let way = l.approach_point(furniture, wp.pos, desk.at, wp.facing);
            if way.is_none_or(|c| l.is_on_a_seat(c)) {
                v.push(format!(
                    "{w}x{h} seed {seed}: {:?} at {:?} from {desk:?}: {way:?}",
                    wp.kind, wp.pos
                ));
            }
        }
    }
    v
}

/// Routes from `pose::desk_leg_end(desk, l).cell`, where the production
/// wander-out leg starts — NOT from the door. Routing from the door made a desk
/// an origin-free bystander, so one stranded on the severed side of a coarse cut
/// never appeared as a route START and the whole class passed through; an
/// unroutable destination degrades the leg to a straight line through furniture.
fn every_wander_destination_is_routable_from_its_desk(
    w: u16,
    h: u16,
    seed: u64,
    l: &SceneLayout,
) -> Vec<String> {
    let mut v = Vec::new();
    let rack_bases: Vec<Bounds> = l
        .fixtures()
        .filter(|f| matches!(f.kind, FixtureKind::CoatRack { .. }))
        .map(|f| {
            let (tl, sz) = coat_rack_ground_at(f.at);
            boxed(tl, sz)
        })
        .collect();
    for leg in wander_legs(l) {
        let Some(path) = &leg.path else {
            v.push(format!("{w}x{h} seed {seed}: {leg} is unroutable"));
            continue;
        };
        if let Some(p) = path
            .windows(2)
            .flat_map(|s| crate::physics::segment_pixels(s[0], s[1]))
            .find(|&p| rack_bases.iter().any(|base| base.contains(p)))
        {
            v.push(format!(
                "{w}x{h} seed {seed}: {leg} steps on a coat rack's base at {p:?}"
            ));
        }
        if let Some((p, wall)) = route_through_wall(l, path) {
            v.push(format!(
                "{w}x{h} seed {seed}: {leg} passes {p:?} inside {:?}",
                wall.footprint()
            ));
        }
    }
    v
}

/// Every seat has an approach from every desk. A meeting chair blocks no floor of
/// its own, so what lies blocked between it and its approach is a sofa, which its
/// visitor would walk over.
fn every_seat_is_entered_from_the_floor_beside_it(
    w: u16,
    h: u16,
    seed: u64,
    l: &SceneLayout,
) -> Vec<String> {
    let mut v = Vec::new();
    for wp in &l.waypoints {
        let furniture = wp.kind.furniture();
        if !furniture_def(furniture).occupies_pos {
            continue;
        }
        let (kind, seat) = (wp.kind, wp.pos);
        for desk in &l.home_desks {
            let Some(a) = l.approach_point(furniture, seat, desk.at, wp.facing) else {
                v.push(format!(
                    "{w}x{h} seed {seed}: {kind:?} {seat:?} has no approach"
                ));
                break;
            };
            let mut between = (seat.x.min(a.x)..=seat.x.max(a.x))
                .flat_map(|x| (seat.y.min(a.y)..=seat.y.max(a.y)).map(move |y| (x, y)));
            if kind == super::WaypointKind::MeetingChair
                && between.any(|(x, y)| !l.is_walkable(x, y))
            {
                v.push(format!(
                    "{w}x{h} seed {seed}: {kind:?} {seat:?} is entered over a sofa, from {a:?}"
                ));
                break;
            }
        }
    }
    v
}

/// A production wander-out leg, named by the desk and waypoint it serves.
struct WanderLeg {
    desk: Point,
    kind: super::WaypointKind,
    origin: Point,
    approach: Point,
    /// `None` when unroutable.
    path: Option<Vec<Point>>,
}

impl std::fmt::Display for WanderLeg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self {
            desk,
            kind,
            origin,
            approach,
            ..
        } = self;
        write!(
            f,
            "desk {desk:?}'s leg {origin:?}->{kind:?} approach {approach:?}"
        )
    }
}

/// Each production wander-out leg, from a desk's leg origin to a waypoint's
/// approach. A shared machine's later visitors end theirs a step aside of it,
/// where [`SceneLayout::may_stop_at`] holds.
fn wander_legs(l: &SceneLayout) -> Vec<WanderLeg> {
    use crate::pathfind::find_path;
    // Deduped: the desk loop otherwise re-routes one `(origin, approach)` pair
    // once per desk sharing that approach cell.
    let mut seen: std::collections::HashSet<(Point, Point)> = std::collections::HashSet::new();
    let mut legs = Vec::new();
    for &desk in &l.home_desks {
        let origin = crate::pose::desk_leg_end(desk, l).cell;
        for wp in &l.waypoints {
            // Without an approach `resolve_wander_target` ambles that cycle.
            let Some(a) = l.approach_point(wp.kind.furniture(), wp.pos, desk.at, wp.facing) else {
                continue;
            };
            if !seen.insert((origin, a)) {
                continue;
            }
            legs.push(WanderLeg {
                desk: desk.at,
                kind: wp.kind,
                origin,
                approach: a,
                path: find_path(&l.walkable, None, origin, a, a),
            });
        }
    }
    legs
}

/// The COARSE twin of [`walkable_is_one_connected_region`]: that one is a
/// 4-connected PIXEL flood, but the router runs on the 4×4 grid, so a ≤3px
/// channel is pixel-connected and coarse-IMPASSABLE — `desk_approach_cell` then
/// returns `None` and every leg for the severed desks
/// degrades to a straight `door→chair` line through furniture.
fn every_home_desk_approach_is_routable_from_the_door(
    w: u16,
    h: u16,
    seed: u64,
    l: &SceneLayout,
) -> Vec<String> {
    use crate::pathfind::find_path;
    let mut v = Vec::new();
    let door = l.door_threshold;
    for (i, &desk) in l.home_desks.iter().enumerate() {
        let Some(approach) = crate::pose::desk_approach_cell(desk, l) else {
            v.push(format!(
                "{w}x{h} seed {seed}: home desk {i} at {desk:?} has NO reachable approach \
                 side — every leg to it falls back to a straight line through the desk"
            ));
            continue;
        };
        let Some(path) = find_path(&l.walkable, None, door, approach, approach) else {
            v.push(format!(
                "{w}x{h} seed {seed}: home desk {i} at {desk:?} has approach {approach:?} \
                 unroutable from the door {door:?} — the coarse grid is severed"
            ));
            continue;
        };
        if let Some((p, wall)) = route_through_wall(l, &path) {
            v.push(format!(
                "{w}x{h} seed {seed}: the leg {door:?}->{approach:?} passes {p:?} inside {:?}",
                wall.footprint()
            ));
        }
    }
    v
}

/// A back-turned desk exists only to face a viewer-facing one across the pod's inner
/// gap. Stated as the PAIRING, not as `pod_row_facing`'s formula a test could only copy.
fn back_turned_desks_face_a_partner_across_the_pod_gap(
    w: u16,
    h: u16,
    seed: u64,
    l: &SceneLayout,
) -> Vec<String> {
    let south: std::collections::HashSet<Point> = l
        .home_desks
        .iter()
        .filter(|d| d.facing == Facing::South)
        .map(|d| d.at)
        .collect();
    let mut v = Vec::new();
    for &HomeDesk { at: d, facing } in &l.home_desks {
        if facing != Facing::North {
            continue;
        }
        let partner = Point {
            x: d.x,
            y: d.y.saturating_sub(DESK_H + INTRA_POD_GAP_Y),
        };
        if !south.contains(&partner) {
            v.push(format!(
                "{w}x{h} seed {seed}: back-turned desk {d:?} has no viewer-facing desk at \
                 {partner:?} — it turns its back on empty floor instead of on a pod partner"
            ));
        }
    }
    v
}

/// A divider crossed by an E-W wall is TWO vertical segments meeting at the
/// cross wall; every corner row must be solid across the wall's whole width, or
/// a walker can stand IN the divider.
fn no_walkable_hole_where_a_vertical_wall_meets_a_horizontal_one(
    w: u16,
    h: u16,
    seed: u64,
    l: &SceneLayout,
) -> Vec<String> {
    let mut v = Vec::new();
    let h_walls: Vec<_> = l
        .room_walls
        .iter()
        .filter_map(|s| match *s {
            WallSegment::Horizontal { y, x0, x1 } => Some((y, x0, x1)),
            WallSegment::Vertical { .. } => None,
        })
        .collect();
    let v_walls = l.room_walls.iter().filter_map(|s| match *s {
        WallSegment::Vertical { x, y0, .. } => Some((x, y0)),
        WallSegment::Horizontal { .. } => None,
    });
    for (vx, vtop) in v_walls {
        for &(hr, hx0, hx1) in &h_walls {
            // Only the crossing that actually trims this segment's north end.
            if hr < vtop
                && vtop - hr <= super::WALL_THICK_H + super::rooms::walls::WALL_BRIDGE_SLACK_PX
                && (hx0..=hx1).contains(&vx)
            {
                for y in hr..vtop {
                    for dx in 0..super::WALL_THICK_V {
                        if l.is_walkable(vx + dx, y) {
                            v.push(format!(
                                "{w}x{h} seed {seed}: walkable HOLE at ({},{y}) in the \
                                 divider corner between H wall @{hr} and V wall @{vtop}",
                                vx + dx,
                            ));
                        }
                    }
                }
            }
        }
    }
    v
}

/// Widths inside the narrow-band DEGRADATION zone the discrete `SWEEP_SIZES`
/// grid structurally skips. Floored by `MIN_LAYOUT_W`; the upper bound is 76,
/// not 64, to cover the FULL single-pod-column window: the desk grid stays one
/// column through buf_w≈70 and only splits to two (two drains, robust) at ≈71,
/// and the discrete grid's nearest points either side are 64 and 80.
pub(super) const NARROW_BAND: std::ops::RangeInclusive<u16> = super::compute::MIN_LAYOUT_W..=76;

/// The heights the narrow scan walks, up to about a 120-row terminal's.
const NARROW_BAND_H: std::ops::RangeInclusive<u16> = super::compute::MIN_LAYOUT_H..=240;

/// The narrow scan's twin at wider floors: the derived height floor opened 45..59, where
/// `pod_rows` collapses to 1 and the appliance aisle sits at its 8px minimum. The
/// discrete grid gives that band 6 points; this walks it at step 1.
#[test]
fn short_band_connectivity_boundary_scan() {
    let mut v = Vec::new();
    for h in super::compute::MIN_LAYOUT_H..60 {
        for &w in &[80, 120, 200] {
            for seed in bare_seeds() {
                let l = swept_layout(Viewport::full(w, h), seed);
                v.extend(walkable_is_one_connected_region(w, h, seed, &l));
                v.extend(every_home_desk_approach_is_routable_from_the_door(
                    w, h, seed, &l,
                ));
            }
        }
    }
    assert_no_violations("short-band-connectivity", v);
}

/// Step-1 sweep across the degradation band, running BOTH connectivity
/// predicates at that resolution: the discrete `SWEEP_SIZES` grid can't cover
/// every size, and a sealed pocket at a size it skips ships silently. Both axes
/// step by 1, because an aisle can seal at one height and open at the next.
#[test]
#[cfg_attr(
    coverage,
    ignore = "an exhaustive sweep outlasts its budget instrumented; `just hack` runs it on every PR"
)]
fn narrow_band_connectivity_boundary_scan() {
    let seeds = bare_seeds();
    let offices: Vec<(u16, u16, u64)> = NARROW_BAND
        .flat_map(|w| NARROW_BAND_H.map(move |h| (w, h)))
        .flat_map(|(w, h)| seeds.iter().map(move |&seed| (w, h, seed)))
        .collect();
    let check = |&(w, h, seed): &(u16, u16, u64)| {
        let l = swept_layout(Viewport::full(w, h), seed);
        let mut v = walkable_is_one_connected_region(w, h, seed, &l);
        v.extend(every_home_desk_approach_is_routable_from_the_door(
            w, h, seed, &l,
        ));
        v
    };
    assert_no_violations_across_cores("narrow-band-connectivity", &offices, check);
}

/// Each pod's vertical extent from the desks ALONE, so the guards below test the
/// layout's output rather than the placement helper's own idea of where the pods are.
fn pod_y_extents(l: &SceneLayout) -> Vec<(u16, u16)> {
    let mut ys: Vec<u16> = l.home_desks.iter().map(|d| d.at.y).collect();
    ys.sort_unstable();
    ys.dedup();
    let mut pods = Vec::new();
    let mut i = 0;
    while i < ys.len() {
        let top = ys[i];
        if ys.get(i + 1) == Some(&(top + DESK_H + INTRA_POD_GAP_Y)) {
            pods.push((top, ys[i + 1] + DESK_GROUND_H));
            i += 2;
        } else {
            pods.push((top, top + DESK_GROUND_H));
            i += 1;
        }
    }
    pods
}

fn free_standing_furniture_never_stands_inside_a_pod(
    w: u16,
    h: u16,
    seed: u64,
    l: &SceneLayout,
) -> Vec<String> {
    let mut v = Vec::new();
    let pods = pod_y_extents(l);
    for d in &l.wall_decor {
        let Some((g, gs)) = furniture_def(d.kind.furniture()).ground_rect(Pivot::TopLeft, d.pos)
        else {
            continue; // wall-hung: no ground contact, nothing to wedge into a pod
        };
        for &(top, bottom) in &pods {
            if !(g.y >= bottom || g.y + gs.h <= top) {
                v.push(format!(
                    "{w}x{h} seed {seed}: {:?}'s ground rows {}..{} fall inside the pod \
                     spanning {top}..{bottom} — free-standing furniture belongs in the \
                     aisles BETWEEN pods, never in a pod's own desk rows or intra-pod gap",
                    d.kind,
                    g.y,
                    g.y + gs.h
                ));
            }
        }
    }
    v
}

/// `snap_inter_pod_ground_y` answers `None` by design and the caller drops the board
/// with no trace, so a broken snap surfaces only as one fewer whiteboard. A lone pod
/// column is exempt, having no spot that hides nothing: see
/// `the_width_floor_stands_no_whiteboard`.
fn the_whiteboard_lands_whenever_an_inter_pod_aisle_exists(
    w: u16,
    h: u16,
    seed: u64,
    l: &SceneLayout,
) -> Vec<String> {
    let has_side_rooms = !l.meeting_rooms.is_empty() || l.pantry.is_some();
    let mut desk_columns: Vec<u16> = l.home_desks.iter().map(|d| d.at.x).collect();
    desk_columns.sort_unstable();
    desk_columns.dedup();
    let lone_pod_column = desk_columns.len() <= usize::from(POD_SIDE);
    if !has_side_rooms || pod_y_extents(l).len() < 2 || lone_pod_column {
        return Vec::new();
    }
    if l.wall_decor
        .iter()
        .any(|d| matches!(d.kind, super::WallDecor::Whiteboard))
    {
        return Vec::new();
    }
    vec![format!(
        "{w}x{h} seed {seed}: {} pod rows leave an inter-pod aisle, but no whiteboard \
         was placed — the snap dropped it silently",
        pod_y_extents(l).len()
    )]
}

fn the_whiteboard_hides_no_desk_and_stands_clear_of_the_walls_and_its_twin(
    w: u16,
    h: u16,
    seed: u64,
    l: &SceneLayout,
) -> Vec<String> {
    let Some(board) = l.fixtures().find(|f| {
        matches!(
            f.kind,
            FixtureKind::Wall {
                kind: super::WallDecor::Whiteboard,
                ..
            }
        )
    }) else {
        return Vec::new();
    };
    let mut v = Vec::new();
    let b = board.visual;
    let as_rect = |v: Bounds| {
        (
            Point { x: v.x, y: v.y },
            Size {
                w: v.width,
                h: v.height,
            },
        )
    };
    for f in l.fixtures().filter(|f| {
        matches!(
            f.kind,
            FixtureKind::Desk(_)
                | FixtureKind::DeskChair(_)
                | FixtureKind::FilingCabinet(_)
                | FixtureKind::Pod { .. }
        )
    }) {
        if rects_overlap(as_rect(b), as_rect(f.visual)) {
            v.push(format!(
                "{w}x{h} seed {seed}: the whiteboard {b:?} over {:?} {:?}",
                f.kind, f.visual
            ));
        }
    }
    for p in &l.wall_pieces {
        if rects_overlap(as_rect(b), p.visual()) {
            v.push(format!(
                "{w}x{h} seed {seed}: the whiteboard {b:?} over the wall {p:?}"
            ));
        }
    }
    for twin in l.fixtures().filter(|f| {
        matches!(
            f.kind,
            FixtureKind::Pod {
                kind: super::PodDecor::Whiteboard,
                ..
            }
        )
    }) {
        let t = twin.visual;
        if !(t.x + t.width <= b.x || b.x + b.width <= t.x) {
            v.push(format!(
                "{w}x{h} seed {seed}: the whiteboard {b:?} in a pod whiteboard's columns {t:?}"
            ));
        }
    }
    v
}

/// The width floor's lone pod column, where an unsnapped board once stood flush
/// against the divider with the desk column east of it and sealed the desks'
/// south: no spot there clears the column, so the floor stands no board.
#[test]
fn the_width_floor_stands_no_whiteboard() {
    let (w, h, seed) = (super::compute::MIN_LAYOUT_W, 120, 3);
    let l =
        SceneLayout::compute(Viewport::full(w, h), None, seed).expect("the width floor lays out");
    assert!(
        !l.wall_decor
            .iter()
            .any(|d| matches!(d.kind, super::WallDecor::Whiteboard)),
        "a lone pod column has no spot that hides nothing"
    );
}

/// A machine is placed only where it clears every sitter, so a corner whose
/// seat check fails is dropped with no trace: every aisle that clears a
/// machine's gates must hold one.
fn each_appliance_lands_wherever_its_aisle_fits(
    w: u16,
    h: u16,
    seed: u64,
    l: &SceneLayout,
) -> Vec<String> {
    use super::compute::{
        PRINTER_MIN_AISLE_H, PRINTER_MIN_AISLE_W, VENDING_MIN_AISLE_H, VENDING_MIN_AISLE_W,
    };
    let mut v = Vec::new();
    let aisle = l.cubicle_aisle;
    for (kind, min_h, min_w) in [
        (
            WaypointKind::VendingMachine,
            VENDING_MIN_AISLE_H,
            VENDING_MIN_AISLE_W,
        ),
        (
            WaypointKind::Printer,
            PRINTER_MIN_AISLE_H,
            PRINTER_MIN_AISLE_W,
        ),
    ] {
        if aisle.height >= min_h
            && aisle.width > min_w
            && !l.waypoints.iter().any(|wp| wp.kind == kind)
        {
            v.push(format!(
                "{w}x{h} seed {seed}: the aisle {aisle:?} fits a {kind:?}, but none stands"
            ));
        }
    }
    let machines: Vec<Bounds> = l
        .fixtures()
        .filter(|f| {
            matches!(
                f.kind,
                FixtureKind::Station {
                    station: super::Station::VendingMachine | super::Station::Printer,
                    ..
                }
            )
        })
        .map(|f| f.visual)
        .collect();
    for m in &machines {
        if !(aisle.x <= m.x && m.x + m.width <= aisle.x + aisle.width) {
            v.push(format!(
                "{w}x{h} seed {seed}: a machine {m:?} leaves the aisle {aisle:?}"
            ));
        }
    }
    if let [a, b] = machines[..]
        && a.shares_columns(b)
    {
        v.push(format!(
            "{w}x{h} seed {seed}: the machines {a:?} and {b:?} share columns"
        ));
    }
    v
}

#[test]
fn desk_capacity_obeys_the_request_law() {
    // A sub-grid, because capacity re-computes the whole layout per n.
    for &(w, h) in &[(50u16, 80u16), (96, 100), (120, 96), (192, 158), (320, 180)] {
        for seed in 0..4u64 {
            let Some(full) = SceneLayout::compute(Viewport::full(w, h), None, seed) else {
                continue;
            };
            let cap = full.home_desks.len();
            for n in [1usize, cap.saturating_sub(1).max(1), cap, cap + 5] {
                let l = SceneLayout::compute(Viewport::full(w, h), Some(n), seed).expect("fits");
                assert_eq!(
                    l.home_desks.len(),
                    n.min(cap),
                    "{w}x{h} seed {seed}: Some({n}) must yield min({n}, cap={cap}) desks"
                );
            }
        }
    }
}

/// The kinds `l` places, as [`every_kind_is_placed_somewhere_in_the_sweep`]
/// names them.
fn placed_kinds(l: &SceneLayout) -> BTreeSet<String> {
    let mut seen = BTreeSet::new();
    for wp in &l.waypoints {
        seen.insert(format!("wp:{:?}", wp.kind));
    }
    for pd in &l.pod_decor {
        seen.insert(format!("pod:{:?}", pd.kind));
    }
    for p in &l.plants {
        seen.insert(format!("plant:{:?}", p.kind));
    }
    for wd in &l.wall_decor {
        seen.insert(format!("wall:{:?}", wd.kind));
    }
    if l.floor_lamp().is_some() {
        seen.insert("floor_lamp".into());
    }
    if l.lounge_side_table().is_some() {
        seen.insert("lounge_side_table".into());
    }
    if l.fish_tank().is_some() {
        seen.insert("fish_tank".into());
    }
    if l.pantry.is_some_and(|p| p.kitchen_island.is_some()) {
        seen.insert("kitchen_island".into());
    }
    if l.couch_sprite_center().is_some() {
        seen.insert("couch".into());
    }
    seen
}

/// Each kind no office of the sweep places, `seen` being those they do.
fn every_kind_is_placed_somewhere_in_the_sweep(seen: &BTreeSet<String>) -> Vec<String> {
    let mut missing: Vec<String> = Vec::new();
    for kind in WaypointKind::ALL {
        let k = format!("wp:{kind:?}");
        if !seen.contains(&k) {
            missing.push(k);
        }
    }
    for kind in PodDecor::ALL {
        let k = format!("pod:{kind:?}");
        if !seen.contains(&k) {
            missing.push(k);
        }
    }
    for kind in PlantKind::ALL {
        let k = format!("plant:{kind:?}");
        if !seen.contains(&k) {
            missing.push(k);
        }
    }
    // BulletinBoard: allowlisted — unplaced by design, registered for pack
    // authors, so it has no push site in compute.
    for kind in WallDecor::ALL
        .iter()
        .filter(|&&k| k != WallDecor::BulletinBoard)
    {
        let k = format!("wall:{kind:?}");
        if !seen.contains(&k) {
            missing.push(k);
        }
    }
    for fixed in [
        "floor_lamp",
        "lounge_side_table",
        "fish_tank",
        "kitchen_island",
        "couch",
    ] {
        if !seen.contains(fixed) {
            missing.push(fixed.into());
        }
    }
    missing
}

/// Seat waypoints carry no ground (the sofa body does), so their honest
/// containment is pos-in-room.
fn every_meeting_slot_sits_in_its_room(w: u16, h: u16, seed: u64, l: &SceneLayout) -> Vec<String> {
    let mut v = Vec::new();
    for wp in &l.waypoints {
        let Some(room_id) = wp.room_id else { continue };
        let Some(b) = l.meeting_room_bounds(room_id) else {
            v.push(format!(
                "{w}x{h} seed {seed}: waypoint {:?} claims room {room_id} but that room has \
                 no bounds",
                wp.kind
            ));
            continue;
        };
        if !b.contains(wp.pos) {
            v.push(format!(
                "{w}x{h} seed {seed}: {:?} slot {:?} sits outside its room {room_id} {b:?}",
                wp.kind, wp.pos
            ));
        }
    }
    v
}

/// `compute` lays a seed out as `FloorVariant::from_seed` picks.
#[test]
fn the_sweep_reaches_every_floor_variant() {
    use super::compute::FloorVariant;
    let missed: Vec<FloorVariant> = FloorVariant::ALL
        .into_iter()
        .filter(|&variant| {
            !SWEEP_SEEDS
                .map(FloorVariant::from_seed)
                .any(|v| v == variant)
        })
        .collect();
    assert!(
        missed.is_empty(),
        "SWEEP_SEEDS lay out no {missed:?} floor — widen SWEEP_SEEDS"
    );
}

/// Positions are arbitrary — only presence/absence in the census matters.
#[test]
fn plant_obstacle_census_honors_repels_plants() {
    let p = |x: u16, y: u16| Point { x, y };
    let rects = super::compute::plant_obstacle_rects(
        Some(p(10, 10)), // fish tank
        Some(p(50, 50)), // floor lamp
        Some(p(60, 60)), // side table
        Some(p(80, 40)), // kitchen island
        &[],             // no meeting rooms
    );
    assert_eq!(
        rects.len(),
        4,
        "every lounge and pantry singleton repels a plant"
    );
    assert!(
        super::compute::plant_obstacle_rects(None, None, None, None, &[]).is_empty(),
        "no singleton, no census"
    );
}

fn scatter_plants_keep_obstacle_clearance_and_survive_by_sliding(
    w: u16,
    h: u16,
    seed: u64,
    l: &SceneLayout,
) -> Vec<String> {
    use super::compute::{PLANT_OBSTACLE_CLEARANCE_PX, ROOMY_BAND_MIN_W};
    let visual_tl = |pos: Point, v: Size| {
        (
            Point {
                x: pos.x.saturating_sub(v.w / 2),
                y: pos.y.saturating_sub(v.h / 2),
            },
            v,
        )
    };
    // The center-anchored predicate the WAYPOINT family needs; the fixed
    // non-waypoint singletons ride `plant_obstacle_rects` instead.
    let within_clearance = |plant_box: (Point, Size), obs_pos: Point, obs_v: Size| {
        let m = PLANT_OBSTACLE_CLEARANCE_PX;
        let (otl, osz) = visual_tl(obs_pos, obs_v);
        let inflated = (
            Point {
                x: otl.x.saturating_sub(m),
                y: otl.y.saturating_sub(m),
            },
            Size {
                w: osz.w + 2 * m,
                h: osz.h + 2 * m,
            },
        );
        super::placement::rects_overlap(plant_box, inflated)
    };
    let mut v = Vec::new();
    for p in &l.plants {
        let pv = furniture_def(p.kind.furniture()).visual;
        let plant_box = visual_tl(p.pos, pv);
        // The SAME `plant_obstacle_rects` census the production settle path uses,
        // never a second copy: a census miss here IS a plant interpenetration.
        for (otl, osz) in super::compute::plant_obstacle_rects(
            l.fish_tank(),
            l.floor_lamp(),
            l.lounge_side_table(),
            l.pantry.and_then(|pr| pr.kitchen_island),
            &l.meeting_rooms,
        ) {
            if super::placement::overlaps_within_clearance(
                plant_box,
                (otl, osz),
                PLANT_OBSTACLE_CLEARANCE_PX,
            ) {
                v.push(format!(
                    "{w}x{h} seed {seed}: plant {:?}@{:?} within clearance of a repels-plants \
                     singleton @{:?}",
                    p.kind, p.pos, otl
                ));
            }
        }
        for wp in &l.waypoints {
            let def = furniture_def(wp.kind.furniture());
            if def.footprint.is_none() {
                continue;
            }
            if within_clearance(plant_box, wp.pos, def.visual) {
                v.push(format!(
                    "{w}x{h} seed {seed}: plant {:?}@{:?} within clearance of {:?}@{:?}",
                    p.kind, p.pos, wp.kind, wp.pos
                ));
            }
        }
    }
    // Pinned only where room exists — a narrower band leaves the slide nowhere
    // to land — so this guards an office-WIDE loss at flagship sizes only.
    if l.cubicle_band.width >= ROOMY_BAND_MIN_W {
        let has = |k: WaypointKind| l.waypoints.iter().any(|w| w.kind == k);
        let aisle = l.cubicle_aisle.y..l.cubicle_aisle.y + l.cubicle_aisle.height;
        let corridor_plant = |kind: PlantKind| {
            let h = furniture_def(kind.furniture()).visual.h;
            l.plants
                .iter()
                .any(|p| p.kind == kind && aisle.contains(&sort_row_at(Pivot::Center, p.pos, h)))
        };
        if has(WaypointKind::VendingMachine) && !corridor_plant(PlantKind::Flower) {
            v.push(format!(
                "{w}x{h} seed {seed}: vending cost the corridor its Flower"
            ));
        }
        if has(WaypointKind::Printer) && !corridor_plant(PlantKind::Succulent) {
            v.push(format!(
                "{w}x{h} seed {seed}: printer cost the corridor its Succulent"
            ));
        }
    }
    v
}

/// Holds `is_visually_clear` to each piece's `opaque`, both ways. The no-`..`
/// destructure of [`SceneLayout::fixtures`] catches a new COLLECTION; this catches
/// a member of an existing one read with the wrong anchor, kind or size — the
/// class that shipped incomplete twice (lounge + the runtime-sized kinds, then
/// the free-standing whiteboard).
fn the_visual_clearance_predicate_agrees_with_the_sweep(
    w: u16,
    h: u16,
    seed: u64,
    l: &SceneLayout,
    pieces: &[Piece],
    probed: &mut u32,
) -> Vec<String> {
    let mut v = Vec::new();
    for p in pieces {
        let (tl, sz) = p.visual;
        if sz.w == 0 || sz.h == 0 {
            continue; // runtime-sized: the table has no rect to centre on
        }
        let mid = Point {
            x: tl.x + sz.w / 2,
            y: tl.y + sz.h / 2,
        };
        if l.is_visually_clear(mid) == p.opaque {
            v.push(format!(
                "{w}x{h} seed {seed}: {} paints over {mid:?}, opaque {}, and the predicate says otherwise",
                p.label, p.opaque
            ));
        }
        *probed += 1;
    }
    v
}

/// The north wall band is a WALL PLANE, not floor — nothing in it is walkable,
/// the elevator included. Its doorway is a hole in the WALL, not in the ground:
/// `door_threshold` already stands clear to the south, so a cut here only ever
/// produced walkable wall, and `creatures::walkable_target` draws wander
/// destinations straight off this mask (#902 — a cat wandering up the channel).
fn no_cell_of_the_north_wall_band_is_walkable(
    w: u16,
    h: u16,
    seed: u64,
    l: &SceneLayout,
) -> Vec<String> {
    let band = l.wall_band_h();
    if band == 0 {
        return vec![format!("{w}x{h} seed {seed}: no wall band to check")];
    }
    (0..band)
        .flat_map(|y| (0..l.walkable.width()).map(move |x| (x, y)))
        .filter(|&(x, y)| l.walkable.is_walkable(x, y))
        .map(|(x, y)| {
            format!(
                "{w}x{h} seed {seed}: ({x},{y}) is walkable inside the wall band \
                 (rows 0..{band}), door at {:?}",
                l.door
            )
        })
        .collect()
}

/// A pot must not stand on the same pixel of every floor. `settle_plant` was
/// already authorised to slide `MAX_PLANT_NUDGE_PX` inward to dodge an
/// obstacle; the seeded first step spends part of that same budget on variety,
/// so this asks only that the budget is actually being spent.
#[test]
fn a_plants_spot_varies_by_floor() {
    use std::collections::HashSet;
    for &(w, h) in &[(96u16, 70u16), (160, 120), (192, 158)] {
        let mut seen: HashSet<Vec<(u16, u16)>> = HashSet::new();
        for f in 0..crate::floor::MAX_FLOORS {
            if let Some(l) =
                SceneLayout::compute(Viewport::full(w, h), None, crate::floor::floor_seed(f))
            {
                seen.insert(l.plants.iter().map(|p| (p.pos.x, p.pos.y)).collect());
            }
        }
        assert!(
            seen.len() > crate::floor::MAX_FLOORS / 2,
            "{w}x{h}: only {} distinct plant arrangements over {} floors — the \
             seeded step is not reaching the pots",
            seen.len(),
            crate::floor::MAX_FLOORS
        );
    }
}

/// Each PASS of the decor bag is a permutation: a floor sees every kind before
/// any repeats. That is the property a bare rotation was picked for, and the
/// reason a plain hash was rejected before it — a shuffled bag has to keep it.
#[test]
fn each_pass_of_the_decor_bag_is_a_permutation_of_the_roster() {
    use crate::layout::PodDecor;
    let n = PodDecor::ALL.len();
    let pass_at = |seed: u64, pass: usize| -> Vec<PodDecor> {
        (0..n)
            .map(|i| super::compute::decor_for_slot(seed, pass * n + i))
            .collect()
    };
    let mut saw_two_orders = false;
    for f in 0..crate::floor::MAX_FLOORS {
        let seed = crate::floor::floor_seed(f);
        for pass in 0..4 {
            let got = pass_at(seed, pass);
            for kind in PodDecor::ALL {
                assert_eq!(
                    got.iter().filter(|k| *k == kind).count(),
                    1,
                    "floor {f} pass {pass}: {kind:?} is not exactly once in {got:?}"
                );
            }
            saw_two_orders |= got != pass_at(seed, 0);
        }
    }
    assert!(
        saw_two_orders,
        "every pass has the SAME order — that is a rotation, not a bag, and a \
         floor wide enough for a second pass repeats it verbatim"
    );
}

/// Every pod-decor kind must be able to open a floor's deal — a one-slot floor
/// renders only whatever the bag deals first, so a kind that never leads is a
/// sprite that never appears there. The rotation this replaced stranded `Tv`
/// exactly that way on all ten production floors.
#[test]
fn every_pod_decor_kind_can_open_a_floor() {
    let mut seen: Vec<crate::layout::PodDecor> = (0..crate::floor::MAX_FLOORS)
        .map(|f| super::compute::decor_for_slot(crate::floor::floor_seed(f), 0))
        .collect();
    seen.sort_by_key(|k| format!("{k:?}"));
    seen.dedup();
    assert_eq!(
        seen.len(),
        crate::layout::PodDecor::ALL.len(),
        "only {seen:?} ever open a floor — a phase modulus that misses the \
         roster strands the rest"
    );
}

/// A wide floor's aisles must not read as one repeating cycle. A rotation can
/// only ever produce `PodDecor::ALL.len()` arrangements however many slots a
/// floor has, because one slot's kind fixes every later one.
#[test]
fn a_wide_floors_decor_order_is_not_one_fixed_cycle() {
    use std::collections::HashSet;
    for &(w, h) in &[(160u16, 120u16), (192, 158), (200, 116)] {
        let seen: HashSet<Vec<crate::layout::PodDecor>> = (0..crate::floor::MAX_FLOORS)
            .filter_map(|f| {
                SceneLayout::compute(Viewport::full(w, h), None, crate::floor::floor_seed(f))
                    .map(|l| l.pod_decor.iter().map(|d| d.kind).collect())
            })
            .collect();
        assert!(
            seen.len() > crate::layout::PodDecor::ALL.len(),
            "{w}x{h}: only {} distinct aisle arrangements over {} floors — no more \
             than a rotation of the roster would give",
            seen.len(),
            crate::floor::MAX_FLOORS
        );
    }
}

/// No two adjacent aisle slots share a kind. The rotation this bag replaced had
/// it by construction; a bag has to be told, because a fresh permutation may
/// open on the kind the last one closed with — two identical pieces in
/// neighbouring aisles is the failure a user sees first.
#[test]
fn no_two_adjacent_aisle_slots_share_a_kind() {
    // Enough passes that the pass BOUNDARY is exercised, not just one bag.
    let span = crate::layout::PodDecor::ALL.len() * 4;
    for f in 0..crate::floor::MAX_FLOORS {
        let seed = crate::floor::floor_seed(f);
        let kinds: Vec<_> = (0..span)
            .map(|i| super::compute::decor_for_slot(seed, i))
            .collect();
        for i in 1..kinds.len() {
            assert_ne!(
                kinds[i],
                kinds[i - 1],
                "floor {f}: slots {} and {i} are both {:?}",
                i - 1,
                kinds[i]
            );
        }
    }
}

/// The seed PACKING, frozen by value. Every other seat/plant test asserts a
/// property that survives any uniform seed — a swapped packing passes all of
/// them while moving every chair and pot, which no other gate notices.
#[test]
fn point_seed_packing_is_frozen() {
    assert_eq!(
        super::decor::point_seed(Point { x: 1, y: 2 }, crate::layout::BARE_OFFICE.x),
        (1u64 << 32) | 2,
        "x occupies the high word and y the low one"
    );
    assert_eq!(
        super::decor::point_seed(Point { x: 0, y: 0 }, crate::layout::BARE_OFFICE.x),
        0
    );
    assert_ne!(
        super::decor::point_seed(Point { x: 3, y: 5 }, crate::layout::BARE_OFFICE.x),
        super::decor::point_seed(Point { x: 5, y: 3 }, crate::layout::BARE_OFFICE.x),
        "the packing must not be symmetric in x and y"
    );
}

/// Under an inset lie only the floor, the walls and the sky: every fixture,
/// seat, waypoint, room, zone and walkable cell lies inside the insets.
fn nothing_is_placed_under_an_inset(viewport: Viewport, seed: u64, l: &SceneLayout) -> Vec<String> {
    let mut v = Vec::new();
    let inner = viewport.inner().expect("the sweep leaves an area inside");
    let mut outside = |what: String, b: Bounds| {
        let at = Point { x: b.x, y: b.y };
        let size = Size {
            w: b.width,
            h: b.height,
        };
        if !rect_in_bounds(at, size, inner) {
            v.push(format!(
                "{viewport:?} seed {seed}: {what} {b:?} reaches under an inset"
            ));
        }
    };
    let point = |p: Point| Bounds {
        x: p.x,
        y: p.y,
        width: 1,
        height: 1,
    };
    for f in l.fixtures() {
        outside(format!("{:?}", f.kind), f.visual);
    }
    for (i, wp) in l.waypoints.iter().enumerate() {
        outside(format!("waypoint[{i}] {:?}", wp.kind), point(wp.pos));
    }
    for (i, d) in l.home_desks.iter().enumerate() {
        outside(
            format!("desk[{i}]'s seat"),
            point(desk_walk_anchor_facing(d.at, d.facing, l.inner)),
        );
    }
    outside("the door's threshold".into(), point(l.door_threshold));
    outside("the corridor".into(), l.corridor);
    outside("the cubicle band".into(), l.cubicle_band);
    outside("the cubicle aisle".into(), l.cubicle_aisle);
    for (i, r) in l.meeting_rooms.iter().enumerate() {
        outside(format!("meeting room {i}"), r.bounds);
    }
    if let Some(p) = l.pantry {
        outside("the pantry".into(), p.bounds);
    }
    for y in 0..l.buf_h {
        for x in 0..l.buf_w {
            if l.is_walkable(x, y) {
                outside("a walkable cell".into(), point(Point { x, y }));
            }
        }
    }
    v
}

/// `l` with its columns counted from `west` and its rows from the canvas top,
/// its cells from row `from` of its area inside its insets: every field the
/// layout places, but the pieces hung from that area's north edge where `hung`
/// drops them, its walls cut at the area's edges.
fn seen_from(l: &SceneLayout, west: u16, from: u16, hung: Hung) -> [(&'static str, String); 10] {
    let inner = l.inner;
    let p = |p: Point| Point { x: p.x - west, ..p };
    let b = |b: Bounds| Bounds { x: b.x - west, ..b };
    let (east, south) = (inner.right(), inner.bottom());
    let walls: Vec<WallSegment> = l
        .room_walls
        .iter()
        .map(|&w| match w {
            WallSegment::Horizontal { y, x0, x1 } => WallSegment::Horizontal {
                y,
                x0: x0.max(inner.x) - west,
                x1: x1 - west,
            },
            WallSegment::Vertical { x, y0, y1 } => WallSegment::Vertical {
                x: x - west,
                y0,
                y1: y1.min(south),
            },
        })
        .collect();
    let cells = |f: &dyn Fn(Point) -> bool| -> String {
        (from..south)
            .flat_map(|y| (inner.x..east).map(move |x| Point { x, y }))
            .map(|q| if f(q) { '.' } else { '#' })
            .collect()
    };
    let fixtures: Vec<_> = l
        .fixtures()
        .filter(|f| hung == Hung::Kept || !hangs_from_the_inset(f.kind))
        .map(|f| {
            let kind = match f.kind {
                // Where the insets leave no room for an exit sign, each wall piece
                // after it is numbered one lower.
                FixtureKind::Wall { kind, .. } => FixtureKind::Wall { item: 0, kind },
                kind => kind,
            };
            (kind, b(f.visual), f.depth)
        })
        .collect();
    let waypoints: Vec<_> = l
        .waypoints
        .iter()
        .map(|w| Waypoint {
            pos: p(w.pos),
            ..*w
        })
        .collect();
    let desks: Vec<_> = l
        .home_desks
        .iter()
        .map(|d| HomeDesk { at: p(d.at), ..*d })
        .collect();
    let zones = (
        b(l.cubicle_band),
        b(l.cubicle_aisle),
        b(l.corridor),
        l.top_margin,
        p(l.door),
        p(l.door_threshold),
    );
    let rooms: Vec<_> = l.meeting_rooms.iter().map(|r| b(r.bounds)).collect();
    let pantry = l.pantry.map(|r| (b(r.bounds), r.counter_size));
    let doorways: Vec<_> = l.doorways.iter().map(|d| (p(d.start), p(d.end))).collect();
    [
        ("fixtures", format!("{fixtures:?}")),
        ("waypoints", format!("{waypoints:?}")),
        ("desks", format!("{desks:?}")),
        ("zones", format!("{zones:?}")),
        ("rooms", format!("{rooms:?}")),
        ("pantry", format!("{pantry:?}")),
        ("walls", format!("{walls:?}")),
        ("doorways", format!("{doorways:?}")),
        ("walkable", cells(&|q| l.is_walkable(q.x, q.y))),
        ("reach", cells(&|q| l.reachable.reaches(q))),
    ]
}

/// Whether [`seen_from`] keeps the pieces hung from the inset's edge.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Hung {
    Kept,
    Dropped,
}

/// The pieces hung from the north edge of an office's area inside its insets,
/// which a top inset moves with the sky.
fn hangs_from_the_inset(kind: FixtureKind) -> bool {
    matches!(
        kind,
        FixtureKind::NeonSign
            | FixtureKind::Clock
            | FixtureKind::Wall {
                kind: WallDecor::ExitSign,
                ..
            }
    )
}

/// An office inside insets stands its top margin where the bare canvas of its
/// width would, but for a top inset deep enough to pin the top margin at
/// [`MIN_WALL_DEPTH`] below it. With no bottom inset and an unpinned top margin,
/// it lays out that canvas's floor field for field, moved by its west inset, the
/// pieces hung from a top inset's edge aside: a top inset moves only the sky. A bottom inset keeps the
/// top margin and re-divides the shorter floor, which the placement checks hold
/// inside every inset themselves ([`check_the_swept_seeds`]). `canvases` holds
/// each canvas laid out at `seed`, so the inset sets sharing one lay it out once.
fn an_office_inside_insets_lays_out_the_canvas_floor(
    viewport: Viewport,
    seed: u64,
    l: &SceneLayout,
    canvases: &mut HashMap<Viewport, SceneLayout>,
    floors: &mut usize,
) -> Vec<String> {
    let mut v = Vec::new();
    let inner = l.inner;
    let canvas = Viewport::full(inner.width, viewport.size.h);
    let bare = canvases.entry(canvas).or_insert_with(|| {
        SceneLayout::compute(canvas, None, seed).expect("the canvas lays out bare")
    });
    let pinned = inner.y + MIN_WALL_DEPTH;
    if l.top_margin != bare.top_margin.max(pinned) {
        v.push(format!(
            "{viewport:?} seed {seed}: its top margin at {}, the canvas's at {}",
            l.top_margin, bare.top_margin
        ));
    }
    if viewport.insets.bottom > 0 || pinned > bare.top_margin {
        return v;
    }
    *floors += 1;
    let hung = if inner.y > 0 {
        Hung::Dropped
    } else {
        Hung::Kept
    };
    if let Some(((field, _), _)) = seen_from(l, inner.x, inner.y, hung)
        .into_iter()
        .zip(seen_from(bare, 0, inner.y, hung))
        .find(|(got, want)| got != want)
    {
        v.push(format!("{viewport:?} seed {seed}: its {field} moved off"));
    }
    v
}

/// The routing grid tiles from the floor plan's own origin: its columns from the
/// west edge inside the insets, its rows lined up on the floor's north edge, so
/// its cells stand where the floor does however the insets frame it. It starts
/// within a cell of the north edge inside the insets, keeping the apron under
/// the wall band routable.
#[test]
fn the_routing_grid_tiles_from_the_floors_origin() {
    use crate::layout::{COARSE_CELL_SIZE, grid_origin};
    let offices = [
        Viewport::full(96, 72),
        inset_viewport(
            128,
            100,
            Insets {
                top: 7,
                right: 3,
                bottom: 5,
                left: 9,
            },
        ),
    ];
    for viewport in offices {
        let l = swept_layout(viewport, 0);
        let (inner, top_margin) = (l.inner, l.top_margin);
        assert_ne!(
            (top_margin - inner.y) % COARSE_CELL_SIZE,
            0,
            "{viewport:?}: the floor's north edge sits on the inner corner's cell pitch, \
             so a grid tiled from inner.y would pass too; the fixture must be off-pitch \
             to pin the origin"
        );
        let origin = grid_origin(&l.walkable);
        assert_eq!(origin.x, inner.x, "{viewport:?}");
        assert_eq!(
            (top_margin - origin.y) % COARSE_CELL_SIZE,
            0,
            "{viewport:?}"
        );
        assert!(
            (inner.y..inner.y + COARSE_CELL_SIZE).contains(&origin.y),
            "{viewport:?}: {origin:?}"
        );
    }
}

/// Inside insets, the office is one connected floor its entrant steps onto,
/// every desk approach routes from the door, every wander leg routes from its
/// desk, and no route cuts a wall corner. Only a west inset puts the routing
/// grid's origin off column 0, so only here does a route that turns on pixels
/// whose `cell_anchor` drops that origin show.
#[test]
#[cfg_attr(
    coverage,
    ignore = "an exhaustive sweep outlasts its budget instrumented; `just hack` runs it on every PR"
)]
fn the_route_sweeps_hold_inside_insets() {
    let offices: Vec<(Viewport, u64)> = inset_offices().collect();
    let check = |&(viewport, seed): &(Viewport, u64)| {
        let l = swept_layout(viewport, seed);
        let Size { w, h } = viewport.size;
        let mut v = walkable_is_one_connected_region(w, h, seed, &l);
        v.extend(the_spawn_threshold_stands_on_the_floor_not_the_wall_apron(
            w, h, seed, &l,
        ));
        v.extend(every_home_desk_approach_is_routable_from_the_door(
            w, h, seed, &l,
        ));
        v.extend(no_route_around_a_wall_corner_cuts_through_it(
            w, h, seed, &l,
        ));
        v.extend(every_wander_destination_is_routable_from_its_desk(
            w, h, seed, &l,
        ));
        v.iter()
            .map(|violation| named_inside(viewport.insets, violation))
            .collect()
    };
    assert_no_violations_across_cores("inset-route", &offices, check);
}

/// A walk leg aims at its agent's [`crate::walk::jitter_aim`], which can stand
/// across a desk row or a wall from where the leg ends, so the sweep routes each
/// desk's way in for several agents, on the floors a user sees, bare and inside
/// insets.
#[test]
#[cfg_attr(
    coverage,
    ignore = "an exhaustive sweep outlasts its budget instrumented; `just hack` runs it on every PR"
)]
fn no_jittered_leg_crosses_blocked_floor() {
    use crate::pathfind::AStarRouter;
    use crate::walk::{LegEnd, LegPlan, Planner};
    let offices: Vec<(Viewport, u64)> = SWEEP_SIZES
        .iter()
        .flat_map(|&(w, h)| {
            (0..crate::floor::MAX_FLOORS).flat_map(move |floor| {
                std::iter::once(Insets::default())
                    .chain(SWEEP_INSETS)
                    .map(move |insets| {
                        (
                            inset_viewport(w, h, insets),
                            crate::floor::floor_seed(floor),
                        )
                    })
            })
        })
        .collect();
    let check = |&(viewport, seed): &(Viewport, u64)| {
        let l = swept_layout(viewport, seed);
        let planner = Planner {
            router: &AStarRouter,
            motion: crate::anim::Motion::Full,
        };
        let from = l.door_threshold;
        let mut v = Vec::new();
        for &desk in &l.home_desks {
            let to = crate::pose::desk_leg_end(desk, &l).cell;
            for agent in 0..8 {
                let id = pixtuoid_core::AgentId::from_parts("probe", &format!("agent-{agent}"));
                let plan = LegPlan {
                    from: LegEnd::standing(from),
                    to: LegEnd::standing(to),
                    intent: crate::physics::WalkIntent::Entry,
                };
                let path = planner.leg(&l, id, plan).path;
                let blocked = path
                    .windows(2)
                    .flat_map(|segment| crate::physics::segment_pixels(segment[0], segment[1]))
                    .find(|&p| p != from && p != to && !l.walkable.is_walkable(p.x, p.y));
                if let Some(p) = blocked {
                    v.push(format!(
                        "{viewport:?} seed {seed}: {id:?}'s leg {from:?}->{to:?} \
                         crosses blocked floor at {p:?}: {path:?}"
                    ));
                }
            }
        }
        v
    };
    assert_no_violations_across_cores("jittered-leg-crosses-blocked-floor", &offices, check);
}
