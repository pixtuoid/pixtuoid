//! The [effects](crate::effects) riding on the display list's figures, drawn on the
//! figure's own art grid: a look authored at [`LOOK_DENSITY`] where the figure
//! is drawn there with a head to set it on, else its
//! [shared look](crate::effects::look), a layout cell per art cell block. A look
//! stays whole down to [`LOOK_SOLID`].

use std::collections::BTreeMap;

use crate::sprite::format::Density;
use crate::sprite::{HeadView, Rgb};

use crate::display::Span;
use crate::display::pen::Pen;
use crate::effects::look::{
    CAP_SHADE, Glyph, Inks, REQUIRES_ACTION_MARK_1X, SLEEP_Z_MAX_DRIFT, SLEEP_Z_MAX_RISE,
    plot_effect, sleep_z_fade, walking_dust_foot,
};
use crate::effects::{Cap, Effect, EffectKind};

/// The density this module's own looks are drawn at.
const LOOK_DENSITY: Density = Density::new(4).expect("nonzero");

/// A point on the art grid, which a look may hang past the buffer's top or
/// west edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct ArtPoint {
    pub(crate) x: i32,
    pub(crate) y: i32,
}

/// A dressed head's brow on the art grid: its mark, the columns it is drawn
/// across there ([`Dress::reach`](crate::character::Dress::reach)) and the view
/// it is seen from, which a cap there takes its shape from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Brow {
    pub(crate) at: ArtPoint,
    pub(crate) reach: (i32, i32),
    pub(crate) view: HeadView,
}

impl Brow {
    /// The brow of the dressed frame `key` draws with `pen`, its 1x art `base`,
    /// with its top-left at `at`: its mark, its column turned with the frame.
    pub(crate) fn of(
        key: &crate::character::CharacterKey,
        pen: Pen,
        base: &crate::pack::DenseFrame<'_>,
        at: crate::layout::Point,
    ) -> Option<Self> {
        let dress = key.dress.as_ref()?;
        let width = pen.art(base.logical.0).0;
        let column = dress.head.column(width, key.frame.flip_x);
        Some(Self {
            at: ArtPoint {
                x: i32::from(pen.art(at.x).0) + i32::from(column),
                y: i32::from(pen.art(at.y).0) + i32::from(dress.head.y),
            },
            reach: dress.reach,
            view: dress.head.view,
        })
    }
}

/// One effect on the figure it rides on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Riding {
    pub(crate) effect: Effect,
    /// The figure's brow, `None` where its frame isn't
    /// [dressed](crate::character::dress_for).
    pub(crate) brow: Option<Brow>,
    /// The figure's own grid.
    pub(crate) pen: Pen,
    /// The theme's colours its look is drawn in.
    pub(crate) inks: Inks,
}

impl Riding {
    /// The logical cells it paints, sorted with the `carrier` figure it rides
    /// on; `None` when it paints nothing this frame.
    pub(crate) fn span(&self, carrier: Span) -> Option<Span> {
        let d = i32::from(self.pen.density().get());
        let mut cells: Option<(i32, i32, i32, i32)> = None;
        self.look(&mut |at, size, _, _| {
            let (x1, y1) = (at.x + size - 1, at.y + size - 1);
            cells = Some(cells.map_or((at.x, at.y, x1, y1), |(a, b, c, e)| {
                (a.min(at.x), b.min(at.y), c.max(x1), e.max(y1))
            }));
        });
        let (x0, y0, x1, y1) = cells?;
        let cell = |a: i32| u16::try_from(a.max(0).div_euclid(d)).unwrap_or(u16::MAX);
        let span = Span {
            x0: cell(x0),
            x1: cell(x1),
            y0: cell(y0),
            y1: cell(y1),
            depth: carrier.depth,
            layer: carrier.layer,
        };
        Some(span)
    }

    /// Its look, as squares of art pixels: each top-left, side, colour and the
    /// share of it covered.
    pub(crate) fn look(&self, emit: &mut impl FnMut(ArtPoint, i32, Rgb, f32)) {
        let (e, inks) = (self.effect, &self.inks);
        let d = self.pen.density();
        if let Some(brow) = self.brow {
            return dense_look(e, brow, inks, emit);
        }
        let d = i32::from(d.get());
        plot_effect(&e, inks, &mut |x, y, c, alpha| {
            let at = ArtPoint {
                x: i32::from(x) * d,
                y: i32::from(y) * d,
            };
            emit(at, d, c, (alpha / LOOK_SOLID).min(1.0));
        });
    }
}

/// A sleeping head's z, rising off the side of the head and drifting away.
const SLEEP_Z: Glyph = Glyph::new(&[
    "######", //
    "....##", //
    "...##.", //
    "..##..", //
    ".##...", //
    "######", //
]);

/// The mark beside the head of an agent blocked on a prompt.
const REQUIRES_ACTION_MARK: Glyph = Glyph::new(&[
    ".####.", //
    "##..##", //
    "##..##", //
    "...##.", //
    "..##..", //
    "..##..", //
    "......", //
    "..##..", //
    "..##..", //
]);

/// The opacity down to which a look stays whole: a dither through a glyph a
/// stroke or two wide breaks it, so it dissolves only on its way out.
const LOOK_SOLID: f32 = 0.3;

/// The walking dust's speckle, kicked up round a foot's sole.
const DUST: Glyph = Glyph::new(&[
    "..#.#..", //
    ".#.#.#.", //
    "#.#.#.#", //
]);

/// `e`'s look at [`LOOK_DENSITY`]: a cap on its rider's `brow`, the rest from
/// where `e` is.
fn dense_look(e: Effect, brow: Brow, inks: &Inks, emit: &mut impl FnMut(ArtPoint, i32, Rgb, f32)) {
    let d = i32::from(LOOK_DENSITY.get());
    match e.kind {
        EffectKind::SleepZ => {
            let Some((alpha, t)) = sleep_z_fade(e.phase) else {
                return;
            };
            let gone = |cells: u16| (t * f32::from(cells) * d as f32) as i32;
            let x = i32::from(e.at.x) * d + gone(SLEEP_Z_MAX_DRIFT);
            let top = i32::from(e.at.y) * d - i32::from(SLEEP_Z.height()) - gone(SLEEP_Z_MAX_RISE);
            let coverage = (alpha / LOOK_SOLID).min(1.0);
            stamp(SLEEP_Z, x, top, emit, (inks.sleep_z, coverage));
        }
        EffectKind::RequiresActionMark { line } => {
            let px = REQUIRES_ACTION_MARK
                .inked()
                .map(|(dx, dy)| ((i32::from(dx), i32::from(dy)), inks.requires_action))
                .collect();
            // Ringed, it stands at the foot of `REQUIRES_ACTION_MARK_1X`'s box: a
            // terminal sets the badge in whole cells, which can reach below the
            // anchor that the box's top is level with.
            let foot = (i32::from(e.at.y) + i32::from(REQUIRES_ACTION_MARK_1X.height())) * d;
            let at = |(dx, dy)| ArtPoint {
                x: i32::from(e.at.x) * d + 1 + dx,
                y: foot - 1 - i32::from(REQUIRES_ACTION_MARK.height()) + dy,
            };
            stamp_ringed(&px, line, at, emit);
        }
        EffectKind::WalkingDust => {
            let foot = walking_dust_foot(e.at, e.phase);
            let x = i32::from(foot.x) * d + d / 2 - i32::from(DUST.width()) / 2;
            let y = i32::from(foot.y) * d - 1;
            stamp(DUST, x, y, emit, (inks.dust, 1.0));
        }
        EffectKind::SubagentCap(cap) => cap_look(cap, brow, emit),
        // A creature's riders have no brow, so `look` plots them as the classic
        // does; steam isn't drawn here.
        EffectKind::PetHeart | EffectKind::SteamPuff | EffectKind::MascotBubble => {}
    }
}

/// A cap's crown, top row first: each row's half-width as a share of the head
/// it covers, a dome flattened on top as a ball cap's is.
const CAP_CROWN: [f32; 8] = [0.47, 0.7, 0.82, 0.9, 0.95, 0.98, 0.99, 1.0];
/// A cap seen from above, row by row as [`CAP_CROWN`] is: a disc.
const CAP_DISC: [f32; 8] = [0.54, 0.82, 0.95, 1.0, 1.0, 0.95, 0.82, 0.54];
/// Rows from an upright cap's crown down to its brim: the visor at the front,
/// the crown carried on over the strap at the back and over the peak in
/// profile.
const CAP_BAND: usize = 3;
/// The visor seen from the front, row by row: its share of the head and the
/// ramp step it is drawn in, its seam, its lit top and its dark lip.
const CAP_VISOR: [(f32, i8); CAP_BAND] = [(1.0, CAP_SHADE), (0.96, 1), (0.82, CAP_SHADE)];
/// The peak in profile, row by row down to the brim: the columns it juts
/// past the crown and its ramp step, its lit top over its underside.
const CAP_PEAK: [(i32, i8); CAP_BAND - 1] = [(4, 1), (6, CAP_SHADE)];
/// The tab under a cap seen from above, row by row from the disc's last: its
/// share of the head, the peak glimpsed past the crown.
const CAP_TAB: [f32; 2] = [0.55, 0.4];
/// The share of the head the seam across a cap seen from above spans.
const CAP_CROSS: f32 = 0.92;
/// Columns a cap is lit along its west edge.
const CAP_LIT_COLUMNS: i32 = 3;
/// Columns a cap is shaded along its east edge.
const CAP_SHADED_COLUMNS: i32 = 2;

/// `cap` with its brim on `brow`, as wide as the head is drawn there: its
/// crown lit on top and west and shaded east, ringed in its line as a dressed
/// figure is, and turned with its figure.
pub(crate) fn cap_look(cap: Cap, brow: Brow, emit: &mut impl FnMut(ArtPoint, i32, Rgb, f32)) {
    let (west, east) = brow.reach;
    let span = |s: f32| {
        let side = |reach: i32| (reach as f32 * s).round() as i32;
        -side(west)..=side(east)
    };
    let ink = |level: i8| cap.ink.ramp(level);
    let (crown, under): (&[f32], usize) = match brow.view {
        HeadView::Front => (&CAP_CROWN, 0),
        HeadView::Back => (&CAP_CROWN, CAP_BAND - 1),
        HeadView::Side => (&CAP_CROWN, CAP_BAND),
        HeadView::Crown => (&CAP_DISC, 0),
    };
    let mut px = BTreeMap::new();
    let rows = crown.iter().map(|&s| span(s));
    for (row, cols) in (0..).zip(rows.chain(std::iter::repeat_n(-west..=east, under))) {
        let (lo, hi) = (*cols.start(), *cols.end());
        for dx in cols {
            let level = if row == 0 || dx < lo + CAP_LIT_COLUMNS {
                1
            } else if dx > hi - CAP_SHADED_COLUMNS {
                CAP_SHADE
            } else {
                0
            };
            px.insert((dx, row), ink(level));
        }
    }
    let mut band = |row: i32, cols: std::ops::RangeInclusive<i32>, c: Rgb| {
        for dx in cols {
            px.insert((dx, row), c);
        }
    };
    let (centre, depth) = ((east - west + 1).div_euclid(2), crown.len() as i32);
    match brow.view {
        HeadView::Front => {
            (1..depth).for_each(|row| band(row, centre..=centre, ink(CAP_SHADE)));
            band(-1, centre - 1..=centre, ink(CAP_SHADE));
            for (row, (s, level)) in (depth..).zip(CAP_VISOR) {
                band(row, span(s), ink(level));
            }
        }
        HeadView::Back => {
            let strap = depth + under as i32;
            (1..strap - 1).for_each(|row| band(row, centre..=centre, ink(CAP_SHADE)));
            band(-1, centre - 1..=centre, ink(CAP_SHADE));
            band(strap - 1, centre - 1..=centre, cap.line);
            band(strap, centre - 2..=centre + 1, ink(CAP_SHADE));
        }
        HeadView::Side => {
            band(-1, centre - 1..=centre, ink(CAP_SHADE));
            let peak = depth + (CAP_BAND - CAP_PEAK.len()) as i32;
            for (row, (jut, level)) in (peak..).zip(CAP_PEAK) {
                band(row, east + 1..=east + jut, ink(level));
            }
        }
        HeadView::Crown => {
            let tab = depth - 1;
            (1..tab).for_each(|row| band(row, centre..=centre, ink(CAP_SHADE)));
            let cross = span(CAP_CROSS);
            band(
                depth / 2,
                cross.start() + 1..=cross.end() - 1,
                ink(CAP_SHADE),
            );
            for row in depth / 2 - 1..=depth / 2 {
                band(row, centre - 1..=centre, ink(CAP_SHADE));
            }
            for (row, s) in (tab..).zip(CAP_TAB) {
                band(row, span(s), ink(CAP_SHADE));
            }
        }
    }
    let Some(bottom) = px.keys().map(|&(_, row)| row).max() else {
        return;
    };
    let sign = if cap.flip { -1 } else { 1 };
    let at = |(dx, row): (i32, i32)| ArtPoint {
        x: brow.at.x + sign * dx,
        y: brow.at.y - bottom + row,
    };
    stamp_ringed(&px, cap.line, at, emit);
}

/// Emit `px`, each cell where `at` puts it, ringed in `line`.
fn stamp_ringed(
    px: &BTreeMap<(i32, i32), Rgb>,
    line: Rgb,
    at: impl Fn((i32, i32)) -> ArtPoint,
    emit: &mut impl FnMut(ArtPoint, i32, Rgb, f32),
) {
    let around = |axis: fn(&(i32, i32)) -> i32| {
        let ends = (i32::MAX, i32::MIN);
        let (lo, hi) = px
            .keys()
            .map(axis)
            .fold(ends, |(lo, hi), v| (lo.min(v), hi.max(v)));
        lo - 1..=hi + 1
    };
    let cols = around(|&(dx, _)| dx);
    let area = around(|&(_, row)| row).flat_map(|row| cols.clone().map(move |dx| (dx, row)));
    for cell in crate::character::outline(area, |dx, row| px.contains_key(&(dx, row))) {
        emit(at(cell), 1, line, 1.0);
    }
    for (&cell, &c) in px {
        emit(at(cell), 1, c, 1.0);
    }
}

/// Emit each of `glyph`'s inked cells from `(x, y)` in colour `c` at `coverage`.
fn stamp(
    glyph: Glyph,
    x: i32,
    y: i32,
    emit: &mut impl FnMut(ArtPoint, i32, Rgb, f32),
    (c, coverage): (Rgb, f32),
) {
    for (dx, dy) in glyph.inked() {
        let at = ArtPoint {
            x: x + i32::from(dx),
            y: y + i32::from(dy),
        };
        emit(at, 1, c, coverage);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The densest art's cap takes its shape from its own frame's view, whatever
    /// the base art's, which the effect carries for the shared look.
    #[test]
    fn a_dense_cap_takes_its_own_frames_view() {
        let look = |base: HeadView, view: HeadView| {
            let cap = Cap {
                ink: Rgb::from_u32(0xececec),
                line: Rgb::from_u32(0x010101),
                view: base,
                flip: false,
            };
            let brow = Brow {
                at: ArtPoint { x: 40, y: 40 },
                reach: (10, 10),
                view,
            };
            let mut drawn = Vec::new();
            cap_look(cap, brow, &mut |at, side, c, _| drawn.push((at, side, c)));
            drawn
        };
        let side = HeadView::Side;
        assert_eq!(look(HeadView::Front, side), look(side, side));
    }

    #[test]
    fn a_z_beside_the_east_edge_rises_inside_the_office() {
        use crate::layout::{Point, SceneLayout, Viewport};
        let layout =
            SceneLayout::compute(Viewport::full(160, 96), None, 0).expect("the office lays out");
        let (east, south) = (layout.inner.right(), layout.inner.bottom());
        let at = crate::sim::anchors::sleep_z_foot(Point { x: east, y: south }, &layout);
        let inks = Inks::of(crate::theme::theme_by_name("normal").expect("normal theme"));
        let brow = Brow {
            at: ArtPoint { x: 0, y: 0 },
            reach: (0, 0),
            view: HeadView::Front,
        };
        let mut reach = None;
        for phase in 0..crate::effects::SLEEP_Z_RISE_MS {
            let z = Effect {
                kind: EffectKind::SleepZ,
                at,
                phase,
            };
            dense_look(z, brow, &inks, &mut |p, side, _, _| {
                reach = reach.max(Some(p.x + side));
            });
        }
        let edge = i32::from(east) * i32::from(LOOK_DENSITY.get());
        let reach = reach.expect("the z is drawn");
        assert!(reach <= edge, "the z reaches {reach}, past {edge}");
    }
}
