//! Composing a frame's [`DisplayList`], the second reader of `SimFrame`. Of the
//! sim's effects it lists those riding on people and creatures
//! ([`effects`](crate::display::effects)); steam stays with the classic pass.
//! It never advances the sim; a mover here would desync the profiles.

use crate::pack::Piece as PackPiece;
use crate::pack::{Desk, DeskProp, OfficeArt};

use super::{
    Art, DisplayList, Figure, Flip, Layer, LightPiece, Piece, PieceKind, Screen, Span, StoodProp,
    depth_sort, fingerprint,
};
use crate::atmosphere::Moment;
use crate::display::pen::{ArtPx, ArtRect, Pen};
use crate::display::text::{Align, LABEL_GAP, LINE_H, TextRole, TextRun, advance, width};
use crate::effects::EffectKind;
use crate::glass_weather::GlassWeather;
use crate::layout::{
    Bounds, DESK_H, Depth, Fixture, FixtureKind, Point, SceneLayout, StationArt, Tie,
};
use crate::pack::NORTH_SOFA_SEAT_ROWS;
use crate::render_scale::RenderScale;
use crate::sim::SimFrame;
use crate::theme::Theme;

/// The front face the cutaway derives under a top-down piece's base-density art
/// (a desk's, the meeting table's), as a fraction of `DESK_H` so it tracks the
/// desk.
/// Without one there is no thickness and the office reads as a floor plan.
const DESK_FRONT_NUMER: u16 = 2;
/// Denominator of [`DESK_FRONT_NUMER`].
const DESK_FRONT_DENOM: u16 = 5;

/// Art pixels between a plain plate's sides or bottom and its text ([`PLATE_H`] says why not the top).
pub(crate) const PLATE_PAD: u16 = 1;

/// A plain plate's height on the art grid: padded below only, since the line's
/// accent rows already clear its capitals above.
pub(crate) const PLATE_H: u16 = LINE_H + PLATE_PAD;

/// A ringed plate's bands round its line's cells on the art grid, from its edge
/// in: the rim, the ring, then the gap, so the ring meets nothing but plate.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlateInsets {
    /// The plate outside the ring.
    pub rim: u16,
    /// The ring's width.
    pub ring_w: u16,
    /// The plate between the ring and the line's cells.
    pub gap: u16,
}

/// A badge's [`PlateInsets`]: a rim and a gap a plain plate's pad wide round a
/// one-pixel ring, the gap counted from the line's whole cells, every row and
/// column of which a glyph may ink.
#[doc(hidden)]
pub const BADGE_INSETS: PlateInsets = PlateInsets {
    rim: PLATE_PAD,
    ring_w: 1,
    gap: PLATE_PAD,
};

impl PlateInsets {
    /// How far in from its plate's edge its line's cells start, on every side.
    const fn line(self) -> u16 {
        self.rim + self.ring_w + self.gap
    }

    /// Its plate's size round a line `cells` wide.
    const fn plate(self, cells: u16) -> (u16, u16) {
        (cells + 2 * self.line(), LINE_H + 2 * self.line())
    }

    /// Its ring's four sides in `plate`.
    pub(crate) fn ring(self, plate: ArtRect) -> [ArtRect; 4] {
        let r = ArtRect {
            x: ArtPx(plate.x.0 + self.rim),
            y: ArtPx(plate.y.0 + self.rim),
            w: ArtPx(plate.w.0.saturating_sub(2 * self.rim)),
            h: ArtPx(plate.h.0.saturating_sub(2 * self.rim)),
        };
        let w = ArtPx(self.ring_w);
        [
            ArtRect { h: w, ..r },
            ArtRect {
                y: ArtPx((r.y.0 + r.h.0).saturating_sub(self.ring_w)),
                h: w,
                ..r
            },
            ArtRect { w, ..r },
            ArtRect {
                x: ArtPx((r.x.0 + r.w.0).saturating_sub(self.ring_w)),
                w,
                ..r
            },
        ]
    }
}

/// `run`'s [`PlateInsets`]: a badge's, where it carries a [ring](TextRun::ring).
pub(crate) fn ring_insets(run: &TextRun) -> Option<PlateInsets> {
    (run.align == Align::Over && run.ring.is_some()).then_some(BADGE_INSETS)
}

/// Whether a pixel painter fills `run`'s plate. A wall board's line lies on the
/// sign's own pixels: on the base art's grid its lines stand closer than a glyph
/// is tall, so a fill would cover the line above.
pub(crate) fn on_plate(run: &TextRun) -> bool {
    !matches!(run.role, TextRole::Brand | TextRole::Star | TextRole::Board)
}

/// A `w`×`h` rect on the art grid, centred on column `centre`, its top at row `top`.
fn centred(centre: ArtPx, top: ArtPx, (w, h): (u16, u16)) -> ArtRect {
    ArtRect {
        x: ArtPx(centre.0.saturating_sub(w / 2)),
        y: top,
        w: ArtPx(w),
        h: ArtPx(h),
    }
}

/// The size of `run`'s plate round `text`: its ring's insets round the cells, else a plain plate.
fn plate_size(run: &TextRun, text: &str) -> (u16, u16) {
    match ring_insets(run) {
        Some(insets) => insets.plate(advance(text).0),
        None => (width(text).0.saturating_add(2 * PLATE_PAD), PLATE_H),
    }
}

/// The cells of art rect `r`, drawn over everything they meet.
fn topmost_span(r: ArtRect, pen: Pen) -> Span {
    Span {
        x0: pen.logical(r.x),
        x1: pen.logical(ArtPx(r.x.0 + r.w.0 - 1)),
        y0: pen.logical(r.y),
        y1: pen.logical(ArtPx(r.y.0 + r.h.0 - 1)),
        depth: u16::MAX,
        layer: Layer::Over,
    }
}

/// `r` [`kept`](crate::display::text::kept) to `within` on the art grid:
/// where it is set, and the columns and rows of it that show.
pub(crate) fn kept_art(
    r: ArtRect,
    within: Bounds,
    pen: Pen,
) -> (ArtRect, [std::ops::Range<u16>; 2]) {
    let axis = |start: ArtPx, len: ArtPx, from: u16, size: u16| {
        let area = pen.art(from).0..pen.art(from.saturating_add(size)).0;
        crate::display::text::kept(start.0, len.0, area)
    };
    let [xs, ys] = [
        axis(r.x, r.w, within.x, within.width),
        axis(r.y, r.h, within.y, within.height),
    ];
    let set = ArtRect {
        x: ArtPx(xs.start),
        y: ArtPx(ys.start),
        ..r
    };
    (set, [xs, ys])
}

/// A badge `run`'s plate on the art grid: centred over its anchor, its bottom
/// [`LABEL_GAP`] rows up, so a ring grows it up and out, never onto the head.
pub(crate) fn badge_plate(run: &TextRun, pen: Pen) -> ArtRect {
    let bottom = pen.art(run.point().y.saturating_sub(LABEL_GAP));
    let plate = centred(pen.art(run.at.x), ArtPx(0), plate_size(run, &run.text()));
    let plate = ArtRect {
        y: ArtPx(bottom.0.saturating_sub(plate.h.0)),
        ..plate
    };
    kept_art(plate, run.within, pen).0
}

/// Where `run`'s line lands on the art grid: the plate a badge or the floor
/// indicator sits on, else the box its glyphs ink. The indicator's plate fills
/// the cell the classic writes it across, not a plain plate's [`PLATE_H`],
/// which would run into the door below; under the pack's density the cell is
/// shorter than a line, and the plate keeps the line.
pub(crate) fn run_rect(run: &TextRun, pen: Pen) -> ArtRect {
    let text = run.text();
    let at = run.point();
    let cell = pen.art(crate::layout::CELL_ROWS).0;
    let rect = match run.align {
        Align::Over => return badge_plate(run, pen),
        Align::Centre => ArtRect {
            h: ArtPx(cell.max(LINE_H)),
            ..centred(pen.art(at.x), pen.art(at.y), plate_size(run, &text))
        },
        Align::Left | Align::Right => {
            let x = pen.art(at.x).0;
            let x = match run.align {
                Align::Right => x.saturating_sub(advance(&text).0),
                _ => x,
            };
            ArtRect {
                x: ArtPx(x),
                y: ArtPx(pen.art(at.y).0 + cell.saturating_sub(LINE_H) / 2),
                w: ArtPx(width(&text).0.max(1)),
                h: ArtPx(LINE_H),
            }
        }
    };
    kept_art(rect, run.within, pen).0
}

/// Where `run`'s line starts in `rect`, its [`run_rect`]: inside its ring and
/// gap, a plate's pad in where it is [on one](on_plate), else at its corner.
pub(crate) fn line_start(run: &TextRun, rect: ArtRect) -> (ArtPx, ArtPx) {
    let (dx, dy) = match ring_insets(run) {
        Some(insets) => (insets.line(), insets.line()),
        None if on_plate(run) => (PLATE_PAD, 0),
        None => (0, 0),
    };
    (ArtPx(rect.x.0 + dx), ArtPx(rect.y.0 + dy))
}

/// What a cutaway frame is drawn with and the next one is too: the office
/// itself, where the sky's look, `altitude` and `now` are what move from frame
/// to frame.
#[derive(Debug, Clone, Copy)]
pub struct Office<'a> {
    /// Where everything stands, in LOGICAL units.
    pub layout: &'a SceneLayout,
    /// The art that draws it.
    pub pack: &'a OfficeArt,
    /// Its colours.
    pub theme: &'a Theme,
    /// Buffer pixels per logical unit.
    pub scale: RenderScale,
}

/// The conditions a frame shows under, when, what its wall board says, how far
/// it is dimmed, and who sets its world text: what moves a frame beyond its
/// office and the sim's world.
#[derive(Debug, Clone, Copy)]
pub struct Showing<'a> {
    /// What the host decides about how it reads.
    pub conditions: crate::floor::Conditions,
    /// The wall-clock instant: the sky, the room's light, the board's flap.
    pub now: std::time::SystemTime,
    /// The wall board, the classic painter's
    /// ([`build_board`](crate::neon_sign::build_board)).
    pub board: &'a crate::neon_sign::BoardModel,
    /// The dim it is drawn under, as [`render`](crate::look::render) passes it.
    pub dim: crate::look::Dim,
    /// Who sets its world text.
    pub text: crate::look::WorldText,
}

/// `frame`'s [`DisplayList`] as `showing` says.
pub(crate) fn compose<'a>(
    frame: &SimFrame,
    office: Office<'a>,
    Showing {
        conditions,
        now,
        board,
        dim,
        text,
    }: Showing<'_>,
    caches: (&mut LightCache, &mut crate::outside::OutsideCache),
) -> DisplayList<'a> {
    let timing = conditions.motion.timing(now);
    let moment = Moment::resolve(
        crate::sky::Sky::at(timing, conditions.weather),
        office.theme,
        frame.floor_place.altitude(),
        timing,
    );
    let mut list = compose_at(frame, office, &moment, (board, text), caches);
    list.dim = dim;
    list
}

/// Compose `frame`'s [`DisplayList`] at `moment`. Every
/// figure, window view and light is resolved here, so painting the list reads
/// neither `frame` nor the moment again.
pub(crate) fn compose_at<'a>(
    frame: &SimFrame,
    office: Office<'a>,
    moment: &Moment,
    (board, text): (&crate::neon_sign::BoardModel, crate::look::WorldText),
    (lights_cache, outside): (&mut LightCache, &mut crate::outside::OutsideCache),
) -> DisplayList<'a> {
    let Office {
        pack, theme, scale, ..
    } = office;
    let ambient = crate::display::light::Ambient::of(&moment.look);
    let inputs = ComposeInputs {
        frame,
        office,
        moment,
        text,
    };
    let (mut collected, mut host_text) = collect_pieces(inputs, outside);
    let flash = crate::display::light::Flash::of(&moment.sky);
    let sign = crate::floor::neon_look(frame.neon, theme).interior;
    host_text.signs = TextRun::signs(
        board,
        (office.layout, text.grid()),
        (frame.floor_place, flash.on(sign)),
        theme,
    );
    collected.extend(signs(office, &host_text.signs));
    let sorted = depth_sort(
        collected
            .into_iter()
            .map(|(span, kind)| (span, (span, kind)))
            .collect(),
    );
    let pieces: Vec<Piece> = sorted
        .into_iter()
        .map(|(span, kind)| Piece {
            span,
            fingerprint: fingerprint(&kind),
            shadow: ground_shadow(span, &kind, pack),
            kind,
        })
        .collect();
    DisplayList {
        lights: lights(inputs, ambient, lights_cache),
        ambient,
        carpet: moment.look.carpet(theme),
        flash,
        // [`compose`] sets it from its `Showing`.
        dim: crate::look::Dim::NONE,
        flash_phase: crate::screen::FlashPhase::of(&moment.sky, frame),
        hovers: pieces.iter().filter_map(Piece::hover).collect(),
        pieces,
        backdrop: crate::display::Backdrop::of(office.layout, theme),
        recolours: crate::display::Recolours::of(theme),
        host_text,
        pack,
        scale,
    }
}

/// Each chitchat bubble over its speaker's badge among `badges`; returns
/// them, as queued.
fn push_bubbles(
    frame: &SimFrame,
    office: Office<'_>,
    badges: &[crate::display::Badge],
    order: &mut Vec<(Span, PieceKind)>,
) -> Vec<TextRun> {
    let pen = Pen::for_pack(office.scale, office.pack);
    let bubbles: Vec<TextRun> = frame
        .chitchat_bubbles
        .iter()
        .filter_map(|bubble| {
            let badge = badges.iter().find(|b| b.agent == bubble.speaker)?;
            Some(TextRun::bubble(bubble, badge, office.theme))
        })
        .collect();
    order.extend(bubbles.iter().map(|run| {
        (
            topmost_span(run_rect(run, pen), pen),
            PieceKind::Text { run: run.clone() },
        )
    }));
    bubbles
}

/// The pet and the gateway mascots, each a figure sorted on the row the sim
/// gave it, with what rides on it straight after.
fn push_creatures(frame: &SimFrame, office: Office<'_>, order: &mut Vec<(Span, PieceKind)>) {
    let Office {
        pack, theme, scale, ..
    } = office;
    let pet = frame.pet.iter().map(|p| {
        let flip = if p.flip { Flip::Horizontal } else { Flip::None };
        (
            p.pos,
            p.sort_row,
            p.anim_name,
            p.frame_idx,
            flip,
            false,
            &p.effects,
            Some(p.target()),
        )
    });
    let mascots = frame.mascots.iter().map(|m| {
        (
            m.pos,
            m.sort_row,
            m.anim_name,
            m.frame_idx,
            Flip::None,
            m.degraded,
            &m.effects,
            m.target(),
        )
    });
    for (at, depth, sprite, frame_idx, flip, degraded, effects, who) in pet.chain(mascots) {
        let (w, h) = crate::pack::densest_frame(pack, sprite, frame_idx, RenderScale::ONE).logical;
        let span = piece_span(crate::layout::Pivot::Center, at, w, h, 0)
            .with_depth(depth)
            .with_layer(Layer::Creature);
        let art = Art {
            sprite,
            frame: frame_idx,
            flip,
        };
        order.push((
            span,
            PieceKind::Creature {
                at,
                art,
                degraded,
                who,
            },
        ));
        let Some(pen) = Pen::new(
            scale,
            crate::pack::densest_frame(pack, sprite, frame_idx, scale).density,
        ) else {
            continue;
        };
        for &effect in effects {
            let riding = crate::display::effects::Riding {
                effect,
                brow: None,
                pen,
                inks: crate::effects::look::Inks::of(theme),
            };
            if let Some(s) = riding.span(span) {
                order.push((s, PieceKind::Effect(riding)));
            }
        }
    }
}

/// The room's own lights (`crate::lighting`) this frame that the cutaway paints.
fn lights(
    ComposeInputs {
        frame,
        office,
        moment,
        text,
    }: ComposeInputs<'_, '_>,
    ambient: crate::display::light::Ambient,
    cache: &mut LightCache,
) -> Vec<LightPiece> {
    let Office {
        layout,
        pack,
        theme,
        scale,
    } = office;
    let lights = crate::lighting::Lights::of(
        layout,
        &moment.look,
        &crate::lighting::LightInputs {
            indoor_scale: frame.indoor_scale,
            neon: frame.neon,
            beat: moment.timing.beat,
            bulbs: crate::lighting::DeskBulbs::of(pack),
            text,
        },
    );
    let pen = Pen::for_pack(scale, pack);
    // Each desk's lamp shines from the bulb its art draws, which the cutaway's
    // art stands on the side the desk faces; the model's is the classic's.
    let lamps: Vec<crate::lighting::Emitter> = layout
        .home_desks
        .iter()
        .zip(&lights.desks)
        .map(|(desk, d)| {
            d.relit_at(bulb_at(desk.at, Desk::facing(desk.facing), pack, scale))
                .lamp
        })
        .collect();
    let inputs = lights
        .spills
        .iter()
        .chain(&lights.floor_lamp)
        .chain(&lamps)
        .chain(std::iter::once(&lights.neon))
        .map(|&emitter| crate::display::light::ViewInputs {
            emitter,
            tint: crate::display::light::tint_of(emitter.kind, theme, frame.neon),
            ambient,
            pen,
            size: (layout.buf_w, layout.buf_h),
        });
    cache.resolve(inputs)
}

/// The last frame's lights beside what each was resolved from, which a frame
/// resolving the same reuses as [`OutsideCache`](crate::outside::OutsideCache)
/// does its views.
#[derive(Debug, Default)]
pub(crate) struct LightCache {
    last: Vec<(crate::display::light::ViewInputs, Option<LightPiece>)>,
}

impl LightCache {
    /// Each of `inputs`' light, in order, but those that lift no pixel a whole
    /// step.
    fn resolve(
        &mut self,
        inputs: impl Iterator<Item = crate::display::light::ViewInputs>,
    ) -> Vec<LightPiece> {
        let last = std::mem::take(&mut self.last);
        let mut pieces = Vec::new();
        for (i, inputs) in inputs.enumerate() {
            // A frame's lights come in the last one's order unless one came
            // or went.
            let kept = last
                .get(i)
                .filter(|(was, _)| *was == inputs)
                .or_else(|| last.iter().find(|(was, _)| *was == inputs))
                .map(|(_, piece)| piece.clone());
            let piece = kept.unwrap_or_else(|| light_piece(&inputs));
            pieces.extend(piece.clone());
            self.last.push((inputs, piece));
        }
        pieces
    }
}

/// The light `inputs` resolve, fingerprinted.
fn light_piece(inputs: &crate::display::light::ViewInputs) -> Option<LightPiece> {
    use std::hash::{Hash, Hasher};
    let (span, view) = crate::display::light::LightView::of(inputs)?;
    let mut h = crate::display::list::fingerprint_hasher();
    view.hash(&mut h);
    Some(LightPiece {
        span,
        fingerprint: h.finish(),
        view: std::sync::Arc::new(view),
        #[cfg(test)]
        kind: inputs.emitter.kind,
    })
}

/// The layout cell of the lamp bulb the `desk` at `at` draws at `scale`: the
/// middle of its [`DESK_BULB_KEY`](crate::pack::DESK_BULB_KEY) pixels.
fn bulb_at(
    at: crate::layout::Point,
    desk: Desk,
    pack: &OfficeArt,
    scale: RenderScale,
) -> crate::layout::Point {
    let (x, y) = pack.desk(desk).at(scale).0.bulb;
    let span = desk_span(pack, desk, at, scale);
    crate::layout::Point {
        x: span.x0 + x,
        y: span.y0 + y,
    }
}

/// Where a piece meets the ground, as the shadow it casts there: on the row under
/// its south edge, a standing figure's under its feet. A sitter is grounded by
/// what they sit on, which casts its own: a desk chair a sitter carries, under
/// the chair. Walls, windows, the elevator, what hangs on a wall and what stands
/// on a desk meet no ground.
pub(crate) fn ground_shadow(
    span: Span,
    kind: &PieceKind,
    pack: &OfficeArt,
) -> Option<crate::ground::Contact> {
    let under = |s: Span| {
        Some(crate::ground::Contact::under(
            s.x0,
            s.x1 - s.x0 + 1,
            s.y1 + 1,
        ))
    };
    match *kind {
        PieceKind::WallSeg { .. }
        | PieceKind::Window { .. }
        | PieceKind::DeskFront { .. }
        | PieceKind::Hung { .. }
        | PieceKind::Door { .. }
        | PieceKind::Neon { .. }
        | PieceKind::Clock { .. }
        | PieceKind::DeskProp(_)
        | PieceKind::Effect(_)
        | PieceKind::Text { .. } => None,
        PieceKind::Character {
            ref figure,
            body,
            chair,
            ..
        } => {
            if figure.shadow {
                under(body)
            } else {
                let at = chair?;
                let (w, h) = art_size(pack, PackPiece::DeskChair);
                under(Span::new(at.x, at.y, w, h, 0))
            }
        }
        // Only the band that reaches the prop's foot meets the ground.
        PieceKind::PropBand { sprite, rows, .. } => (rows.1 == art_size(pack, sprite).1)
            .then(|| under(span))
            .flatten(),
        PieceKind::Desk { .. }
        | PieceKind::Chair { .. }
        | PieceKind::Table { .. }
        | PieceKind::Prop { .. }
        | PieceKind::Animated { .. }
        | PieceKind::Creature { .. } => under(span),
    }
}

/// The room's signs, `runs`, as the pixel font sets them.
fn signs(office: Office<'_>, runs: &[TextRun]) -> Vec<(Span, PieceKind)> {
    let pen = Pen::for_pack(office.scale, office.pack);
    set_signs(runs, pen)
        .into_iter()
        .map(|(run, rect)| {
            (
                topmost_span(rect, pen),
                PieceKind::Text { run: run.clone() },
            )
        })
        .collect()
}

/// The signs of `runs` the pixel font sets on `pen`'s grid, each where it
/// lands there: every painter that bakes them sets these.
pub(crate) fn set_signs(runs: &[TextRun], pen: Pen) -> Vec<(&TextRun, ArtRect)> {
    // On the base art's grid the pixel font is too wide for the sign.
    TextRun::set_first(
        runs,
        |run| (run.point().y, run_rect(run, pen)),
        |&(y, r), &(line, rect)| y == line && meets(r, rect),
    )
    .into_iter()
    .map(|(run, (_, rect))| (run, rect))
    .collect()
}

/// The logical cells `run`'s line takes on `pen`'s grid ([`run_rect`]): where
/// a pointer names a run the cutaway drew.
pub(crate) fn run_box(run: &TextRun, pen: Pen) -> Bounds {
    let r = run_rect(run, pen);
    units_box([r.x.0..r.x.0 + r.w.0, r.y.0..r.y.0 + r.h.0], pen)
}

/// The logical cells of `run` on `pen`'s grid its painter shows on a `canvas`:
/// [`run_rect`] cut where [`kept_art`] and the canvas's far edges cut it.
pub(crate) fn shown_box(run: &TextRun, pen: Pen, canvas: crate::layout::Size) -> Bounds {
    let (_, shown) = kept_art(run_rect(run, pen), run.within, pen);
    let b = units_box(shown, pen);
    let (x, y) = (b.x.min(canvas.w), b.y.min(canvas.h));
    Bounds {
        x,
        y,
        width: b.right().min(canvas.w) - x,
        height: b.bottom().min(canvas.h) - y,
    }
}

/// The logical cells holding any of the art columns and rows `[xs, ys]`.
fn units_box([xs, ys]: [std::ops::Range<u16>; 2], pen: Pen) -> Bounds {
    let units = |r: std::ops::Range<u16>| {
        let start = pen.logical(ArtPx(r.start));
        let end = if r.is_empty() {
            start
        } else {
            r.end.div_ceil(pen.density().get())
        };
        start..end
    };
    let (xs, ys) = (units(xs), units(ys));
    Bounds {
        x: xs.start,
        y: ys.start,
        width: xs.end - xs.start,
        height: ys.end - ys.start,
    }
}

/// Whether `a` and `b` share an art pixel.
fn meets(a: ArtRect, b: ArtRect) -> bool {
    a.x.0 < b.x.0 + b.w.0 && b.x.0 < a.x.0 + a.w.0 && a.y.0 < b.y.0 + b.h.0 && b.y.0 < a.y.0 + a.h.0
}

/// Every piece the frame draws but its signs' text, which `compose_at` adds
/// after this call, each with its [`Span`]. At one depth and layer, push order
/// breaks the tie, so it is part of the result.
fn collect_pieces(
    inputs: ComposeInputs<'_, '_>,
    outside: &mut crate::outside::OutsideCache,
) -> (Vec<(Span, PieceKind)>, crate::display::text::HostRuns) {
    let ComposeInputs {
        frame,
        office,
        moment,
        ..
    } = inputs;
    let layout = office.layout;
    let mut order: Vec<(Span, PieceKind)> = Vec::new();
    push_windows(
        office,
        moment,
        &GlassWeather::of(moment),
        &mut order,
        outside,
    );
    let mut badges = Vec::new();
    let carried = push_characters(frame, office, (&mut order, &mut badges));
    let host_text = crate::display::text::HostRuns {
        bubbles: push_bubbles(frame, office, &badges, &mut order),
        badges: badges.into(),
        ..Default::default()
    };
    push_creatures(frame, office, &mut order);
    for fixture in layout.fixtures().filter(|f| inputs.text.hangs(f.kind)) {
        push_fixture(fixture, inputs, &carried, &mut order);
    }
    wall_segments(layout, crate::glass::WallTrim::of(office.theme), &mut order);
    (order, host_text)
}

#[derive(Clone, Copy)]
struct ComposeInputs<'a, 'f> {
    frame: &'f SimFrame,
    office: Office<'a>,
    moment: &'f Moment,
    /// Who sets the frame's world text, which decides what hangs
    /// ([`WorldText::hangs`](crate::look::WorldText::hangs)).
    text: crate::look::WorldText,
}

/// How `fixture` ties a figure at its row here: the roster's tie, but for
/// the lounge couch.
fn tie_of(fixture: Fixture) -> Option<Tie> {
    use FixtureKind as K;
    let Depth::Sorted { tie, .. } = fixture.depth else {
        return None;
    };
    Some(match fixture.kind {
        // Seen from behind, facing the window, where the classic draws its front.
        K::LoungeCouch => Tie::FixtureOver,
        K::Desk(_)
        | K::FilingCabinet(_)
        | K::DeskChair(_)
        | K::Station { .. }
        | K::Plant { .. }
        | K::Pod { .. }
        | K::Wall { .. }
        | K::MeetingRug { .. }
        | K::MeetingSofa { .. }
        | K::MeetingTable { .. }
        | K::MeetingChair { .. }
        | K::CoatRack { .. }
        | K::Doormat { .. }
        | K::NoticeBoard { .. }
        | K::LoungeRug
        | K::SideTable
        | K::FloorLamp
        | K::FishTank
        | K::KitchenIsland
        | K::PantryMat
        | K::IslandMat
        | K::WaterCooler
        | K::TrashBin
        | K::Door
        | K::Runner
        | K::NeonSign
        | K::Clock => tie,
    })
}

/// The row the cutaway sorts a fixture on: a backdrop one at the very back.
fn sort_row(depth: Depth) -> u16 {
    match depth {
        Depth::Backdrop => 0,
        Depth::Sorted { row, .. } => row,
    }
}

/// Where to centre art of `b`'s size so it lands on `b`.
fn centre_of(b: Bounds) -> Point {
    Point {
        x: b.x + b.width / 2,
        y: b.y + b.height / 2,
    }
}

/// Queue one of the roster's fixtures, sorted on its depth ([`sort_row`]). A
/// desk chair whose desk is in `carried` rides its sitter's piece instead.
fn push_fixture(
    fixture: Fixture,
    inputs: ComposeInputs<'_, '_>,
    carried: &[Point],
    order: &mut Vec<(Span, PieceKind)>,
) {
    use FixtureKind as K;
    let ComposeInputs {
        frame,
        office,
        moment,
        ..
    } = inputs;
    let Office {
        layout,
        pack,
        theme,
        ..
    } = office;
    let depth = sort_row(fixture.depth);
    let first = order.len();
    let centre = centre_of(fixture.visual);
    let top_left = Point {
        x: fixture.visual.x,
        y: fixture.visual.y,
    };
    match fixture.kind {
        K::Desk(i) => push_desk(i, inputs, depth, order),
        K::FilingCabinet(_) => push_art(
            order,
            pack,
            centre,
            Art::still(PackPiece::FilingCabinet),
            depth,
            Playback::Held,
        ),
        K::DeskChair(i) => {
            let desk = layout.home_desks[i.0];
            if carried.contains(&desk.at) {
                return;
            }
            if let Some((span, at)) = chair_span(pack, desk.facing, desk.at, layout.inner) {
                order.push((span.with_depth(depth), PieceKind::Chair { at }));
            }
        }
        K::Station { waypoint, station } => {
            let at = fixture.at;
            let mut appliance = |sprite| {
                let anim = pack.piece(sprite);
                let busy = frame.occupied_waypoints.contains(&waypoint);
                let art = Art {
                    sprite,
                    frame: crate::pack::appliance_frame_index(anim, busy, moment.timing.beat),
                    flip: Flip::None,
                };
                push_art(order, pack, at, art, depth, Playback::Looping);
            };
            match station.art() {
                StationArt::PantryCounter => {
                    let sprite = crate::layout::pantry_counter_anim(fixture.visual.width);
                    push_art(order, pack, at, Art::still(sprite), depth, Playback::Held);
                }
                StationArt::SnackShelf => push_art(
                    order,
                    pack,
                    at,
                    Art::still(PackPiece::SnackShelf),
                    depth,
                    Playback::Held,
                ),
                StationArt::Appliance(sprite) => appliance(sprite),
            }
        }
        K::Plant { kind, .. } => push_held_or_looping(
            order,
            pack,
            centre,
            frame.occasion.art(kind.piece()),
            moment.timing.beat,
            depth,
        ),
        K::Pod { kind, .. } => push_held_or_looping(
            order,
            pack,
            centre,
            frame.occasion.art(kind.piece()),
            moment.timing.beat,
            depth,
        ),
        K::Wall { kind, .. } if kind.stands_on_floor() => push_art(
            order,
            pack,
            centre,
            Art::still(kind.piece()),
            depth,
            Playback::Held,
        ),
        K::Wall { kind, .. } => push_hung(order, pack, top_left, kind.piece(), depth),
        K::NoticeBoard { .. } => push_hung(order, pack, top_left, PackPiece::NoticeBoard, depth),
        // A back-view sofa splits into bands its sitter sorts between
        // ([`push_sofa`]), so it lays its own layers.
        K::MeetingSofa { faces_away, .. } => {
            if let Some(tie) = tie_of(fixture) {
                push_sofa(order, pack, fixture.at, faces_away, tie);
            }
            return;
        }
        K::LoungeCouch => {
            if let Some(tie) = tie_of(fixture) {
                push_sofa(order, pack, centre, true, tie);
            }
            return;
        }
        K::MeetingTable { .. } => {
            let table = crate::layout::furniture_def(crate::layout::Furniture::MeetingTable).visual;
            let face = face_rows(pack, PackPiece::MeetingTable, office.scale);
            order.push((
                piece_span(crate::layout::Pivot::Center, centre, table.w, table.h, face)
                    .with_depth(depth),
                PieceKind::Table { at: centre },
            ));
        }
        // The art's back is west, for a sitter facing east.
        K::MeetingChair { facing, .. } => {
            let flip = if facing == crate::layout::Facing::East {
                Flip::None
            } else {
                Flip::Horizontal
            };
            let art = Art {
                sprite: PackPiece::MeetingChair,
                frame: 0,
                flip,
            };
            push_art(order, pack, centre, art, depth, Playback::Held);
        }
        K::CoatRack { .. } => push_art(
            order,
            pack,
            centre,
            Art::still(PackPiece::CoatRack),
            depth,
            Playback::Held,
        ),
        K::SideTable => push_art(
            order,
            pack,
            centre,
            Art::still(PackPiece::SideTable),
            depth,
            Playback::Held,
        ),
        K::FloorLamp => push_art(
            order,
            pack,
            centre,
            Art::still(PackPiece::FloorLamp),
            depth,
            Playback::Held,
        ),
        K::KitchenIsland => push_art(
            order,
            pack,
            centre,
            Art::still(PackPiece::KitchenIsland),
            depth,
            Playback::Held,
        ),
        K::TrashBin => push_art(
            order,
            pack,
            centre,
            Art::still(PackPiece::PantryBin),
            depth,
            Playback::Held,
        ),
        K::FishTank => push_looping(
            order,
            pack,
            centre,
            PackPiece::FishTank,
            moment.timing.beat,
            depth,
        ),
        K::WaterCooler => push_looping(
            order,
            pack,
            centre,
            PackPiece::WaterCooler,
            moment.timing.beat,
            depth,
        ),
        K::Door => {
            let (w, h) = art_size(pack, PackPiece::Door);
            order.push((
                piece_span(crate::layout::Pivot::TopLeft, top_left, w, h, 0).with_depth(depth),
                PieceKind::Door {
                    at: top_left,
                    frame: frame.door_frame,
                },
            ));
        }
        K::NeonSign => {
            let look = crate::floor::neon_look(frame.neon, theme);
            let b = fixture.visual;
            order.push((
                Span::new(b.x, b.y, b.width, b.height, 0).with_depth(depth),
                PieceKind::Neon {
                    at: b,
                    tube: look.tube,
                    edge: look.edge,
                    interior: look.interior,
                },
            ));
        }
        K::Clock => {
            let b = fixture.visual;
            order.push((
                Span::new(b.x, b.y, b.width, b.height, 0).with_depth(depth),
                PieceKind::Clock {
                    at: top_left,
                    reading: crate::sky::clock_reading(moment.timing.now),
                    hand: theme.office.clock_hand,
                },
            ));
        }
        // The backdrop lays them ([`Covering`](crate::display::Covering)).
        K::MeetingRug { .. }
        | K::LoungeRug
        | K::Doormat { .. }
        | K::PantryMat
        | K::IslandMat
        | K::Runner => {}
    }
    if let Some(tie) = tie_of(fixture) {
        for (span, _) in &mut order[first..] {
            *span = span.with_layer(Layer::from(tie));
        }
    }
}

/// Whether an art piece's frame moves between builds.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Playback {
    Held,
    Looping,
}

fn push_art(
    order: &mut Vec<(Span, PieceKind)>,
    pack: &OfficeArt,
    at: Point,
    art: Art,
    depth: u16,
    playback: Playback,
) {
    let (w, h) = art_size(pack, art.sprite);
    let kind = match playback {
        Playback::Held => PieceKind::Prop { at, art },
        Playback::Looping => PieceKind::Animated { at, art },
    };
    order.push((
        piece_span(crate::layout::Pivot::Center, at, w, h, 0).with_depth(depth),
        kind,
    ));
}

fn push_looping(
    order: &mut Vec<(Span, PieceKind)>,
    pack: &OfficeArt,
    at: Point,
    sprite: PackPiece,
    beat: crate::anim::Beat,
    depth: u16,
) {
    let art = Art {
        sprite,
        frame: crate::pack::looping_frame_index(pack.piece(sprite), beat),
        flip: Flip::None,
    };
    push_art(order, pack, at, art, depth, Playback::Looping);
}

/// Queue `sprite` centred on `at`, looping on `beat` when it has frames to
/// loop: a plant or aisle piece in the art its occasion draws it in.
fn push_held_or_looping(
    order: &mut Vec<(Span, PieceKind)>,
    pack: &OfficeArt,
    at: Point,
    sprite: PackPiece,
    beat: crate::anim::Beat,
    depth: u16,
) {
    if pack.piece(sprite).frames().len() > 1 {
        push_looping(order, pack, at, sprite, beat, depth);
    } else {
        push_art(order, pack, at, Art::still(sprite), depth, Playback::Held);
    }
}

fn push_hung(
    order: &mut Vec<(Span, PieceKind)>,
    pack: &OfficeArt,
    at: Point,
    sprite: PackPiece,
    depth: u16,
) {
    let (w, h) = art_size(pack, sprite);
    order.push((
        piece_span(crate::layout::Pivot::TopLeft, at, w, h, 0).with_depth(depth),
        PieceKind::Hung { at, sprite },
    ));
}

/// Desk `i` in its facing's art, its screen lit by the classic painter's own
/// rule ([`desk_screen_glow`](crate::lighting::desk_screen_glow)) from the
/// sim's observation, so the profiles never disagree about WHICH screens are
/// lit; sorted on `depth`.
fn push_desk(
    i: pixtuoid_core::state::FloorLocalDeskIndex,
    inputs: ComposeInputs<'_, '_>,
    depth: u16,
    order: &mut Vec<(Span, PieceKind)>,
) {
    let ComposeInputs {
        frame,
        office,
        moment,
        ..
    } = inputs;
    let Office {
        layout,
        pack,
        theme,
        scale,
    } = office;
    let crate::layout::HomeDesk { at: d, facing } = layout.home_desks[i.0];
    let desk = Desk::facing(facing);
    let props = frame.desk(i);
    let screen = Screen::of(
        crate::lighting::desk_screen_glow(
            crate::sim::desk_occupant(&frame.agents, i),
            facing,
            frame.seated_agents.get(&i).copied().unwrap_or(false),
            theme,
        ),
        props.scanline,
        crate::lighting::screen_idle(facing, moment.look.darkness, frame.indoor_scale),
        theme,
    );
    let span = desk_span(pack, desk, d, scale).with_depth(depth);
    order.push((
        span,
        PieceKind::Desk {
            at: d,
            desk,
            screen,
        },
    ));
    push_desk_props(&props, (desk, span), office, order);
    if desk.front().is_some() {
        order.push((
            span,
            PieceKind::DeskFront {
                at: d,
                desk,
                screen,
            },
        ));
    }
}

/// What stands on the `desk` that paints `span`, each at the art's own
/// mark for it, sorted with the desk: the cup where there is one, the token
/// tower at its tier and the sheet falling onto it.
fn push_desk_props(
    props: &crate::sim::DeskProps,
    (desk, span): (Desk, Span),
    office: Office<'_>,
    order: &mut Vec<(Span, PieceKind)>,
) {
    let Office { pack, scale, .. } = office;
    let (art, _, k) = pack.desk(desk).at(scale);
    let k = k.get();
    let (x0, y0) = (scale.to_buffer(span.x0), scale.to_buffer(span.y0));
    // A mark's cell, as the buffer column of its west edge and row past its foot.
    let mark = |prop: DeskProp| {
        let (mx, my) = art.props[prop];
        (x0 + mx * k, y0 + (my + 1) * k)
    };
    let mirrored = desk.mirrors_props();
    // Stand frame `frame` of `sprite` on the mark cell at `(x, foot)`, turned as
    // its desk turns it; where its top lands.
    let mut stand = |sprite: PackPiece, frame: usize, (x, foot): (u16, u16)| {
        let f = crate::pack::densest_frame(pack, sprite, frame, scale);
        let b = f.blit_at.get();
        let (w, h) = (f.frame.width() * b, f.frame.height() * b);
        let x = crate::pack::prop_left(x, k, w, mirrored)?;
        let y = foot.checked_sub(h)?;
        let s = scale.get();
        let cells = |at: u16, len: u16| (at / s, (at + len - 1) / s - at / s + 1);
        let ((cx, cw), (cy, ch)) = (cells(x, w), cells(y, h));
        let prop = StoodProp {
            sprite,
            frame,
            at: (x, y),
            flip: if mirrored {
                Flip::Horizontal
            } else {
                Flip::None
            },
        };
        order.push((
            Span::new(cx, cy, cw, ch, 0)
                .with_depth(span.depth)
                .with_layer(span.layer),
            PieceKind::DeskProp(prop),
        ));
        Some(y)
    };
    if props.cup.is_some() {
        stand(PackPiece::DeskCup, 0, mark(DeskProp::Cup));
    }
    let Some(tier) = usize::from(props.token_tier).checked_sub(1) else {
        return;
    };
    let tower = mark(DeskProp::Tower);
    let Some(top) = stand(PackPiece::TokenTower, tier, tower) else {
        return;
    };
    let x = tower.0;
    // The sheet lands as the pile's next sheet: at its full fall it is gone.
    let rest = props
        .sheet_fall
        .and_then(|fallen| crate::token_meter::SHEET_FALL_PX.checked_sub(fallen))
        .filter(|&rest| rest > 0);
    if let Some(rest) = rest {
        let foot = top.checked_sub((rest - 1) * scale.get());
        if let Some(foot) = foot {
            stand(PackPiece::TokenSheet, 0, (x, foot));
        }
    }
}

/// The box a `desk` at `at` occupies at `scale`: the art and the face rows
/// [`face_rows`] derives under it, sorted on the last of those. A taller art
/// grows upward from the same bottom row
/// ([`desk_art_top`](crate::pack::desk_art_top)), so its depth never moves.
pub(crate) fn desk_span(
    pack: &OfficeArt,
    desk: Desk,
    at: crate::layout::Point,
    scale: RenderScale,
) -> Span {
    let art = desk.piece();
    let (w, h) = art_size(pack, art);
    piece_span(
        crate::layout::Pivot::TopLeft,
        crate::layout::Point {
            x: at.x,
            y: crate::pack::desk_art_top(pack, at.y, h),
        },
        w,
        h,
        face_rows(pack, art, scale),
    )
}

/// The rows of front face the cutaway derives under a top-down piece's `art`
/// at `scale`: a desk's, the meeting table's.
///
/// Only this profile draws a density variant (the classic painter's scale is 1,
/// where `densest_frame` returns the base), so `@Nx` art is authored for this
/// profile with its whole front; a derived face under it would read as a plank
/// on the ground.
pub(crate) fn face_rows(pack: &OfficeArt, art: PackPiece, scale: RenderScale) -> u16 {
    if crate::pack::densest_frame(pack, art, 0, scale)
        .density
        .get()
        > 1
    {
        0
    } else {
        desk_front_h()
    }
}

/// The chair's box and top-left at a desk facing `facing`, placed and keyed by
/// the layout's rules
/// ([`desk_chair_top_left`](crate::layout::desk_chair_top_left),
/// [`desk_chair_sort_row`](crate::layout::desk_chair_sort_row)); `None` where
/// those stand no chair.
fn chair_span(
    pack: &OfficeArt,
    facing: crate::layout::Facing,
    desk: crate::layout::Point,
    inner: Bounds,
) -> Option<(Span, crate::layout::Point)> {
    let at = crate::layout::desk_chair_top_left(desk, facing, inner)?;
    let (w, h) = art_size(pack, PackPiece::DeskChair);
    let span = piece_span(crate::layout::Pivot::TopLeft, at, w, h, 0)
        .with_depth(crate::layout::desk_chair_sort_row(desk, facing));
    Some((span, at))
}

/// Queue every character and its badge, and return the desks whose chairs
/// they carry, so [`push_fixture`] stands none of those again.
fn push_characters(
    frame: &SimFrame,
    office: Office<'_>,
    (order, badges): (&mut Vec<(Span, PieceKind)>, &mut Vec<crate::display::Badge>),
) -> Vec<crate::layout::Point> {
    let Office {
        layout,
        pack,
        theme,
        scale,
    } = office;
    let pen = Pen::for_pack(scale, pack);
    let namesakes = crate::nameplate::Namesakes::of(&frame.agents);
    let mut carried = Vec::new();
    // Every badge lies over the room, so only their order puts a nearer figure's on top.
    let mut far_to_near: Vec<_> = frame.characters.iter().collect();
    far_to_near.sort_by_key(|c| c.sort_row);
    for c in far_to_near {
        let agent = &frame.agents[c.agent_idx];
        let pose = crate::character::SpritePose::of(c, agent, theme);
        // The frame `paint_figure` draws: an animation's frames need not
        // share a size.
        let base =
            crate::pack::densest_frame(pack, pose.anim_name, pose.frame_idx, RenderScale::ONE);
        let (w, h) = base.logical;
        let key = crate::character::character_key(pose, agent, pack, scale);
        let seat = c.seat_desk;
        let chair = seat.and_then(|d| chair_span(pack, d.facing, d.at, layout.inner));
        if let (Some(d), Some(_)) = (seat, chair) {
            carried.push(d.at);
        }
        let badge_ceiling = seat.map(|d| desk_span(pack, Desk::facing(d.facing), d.at, scale).y0);
        let at = cutaway_top_left(c);
        let shadow = !c.seated;
        // The drawn box reaches up over the hair its style dresses it in, as
        // far as the top inset's edge, where `paint_figure` cuts it.
        let hair = key
            .dress
            .as_ref()
            .map_or(0, |d| d.rise.div_ceil(key.frame.density.get()))
            .min(at.y.saturating_sub(layout.inner.y));
        let top = crate::layout::Point {
            x: at.x,
            y: at.y - hair,
        };
        let span = occupant_span(
            piece_span(crate::layout::Pivot::TopLeft, top, w, h + hair, 0),
            c.sort_row,
            chair.map(|(span, _)| span),
        );
        let anchor = crate::sim::anchors::badge_anchor(
            top,
            crate::layout::Size { w, h: h + hair },
            badge_ceiling,
        );
        let mut riders = riders(
            c,
            &key,
            crate::display::effects::Brow::of(&key, &base, at),
            scale,
            crate::effects::look::Inks::of(theme),
        );
        // The sim hung them from the classic's badge; hair and breath move this one.
        for r in &mut riders {
            match r.effect.kind {
                EffectKind::RequiresActionMark { .. } => {
                    r.effect.at = crate::sim::anchors::mark_top_left(anchor, layout);
                }
                EffectKind::SleepZ => {
                    r.effect.at = crate::sim::anchors::sleep_z_foot(anchor, layout);
                }
                EffectKind::WalkingDust
                | EffectKind::PetHeart
                | EffectKind::SteamPuff
                | EffectKind::MascotBubble
                | EffectKind::SubagentCap(_) => {}
            }
        }
        // Dust lies on the ground under its walker; the rest ride over them.
        let ride = |order: &mut Vec<(Span, PieceKind)>, beneath: bool| {
            for r in riders.iter().filter(|r| r.effect.kind.beneath() == beneath) {
                if let Some(s) = r.span(span) {
                    order.push((s, PieceKind::Effect(*r)));
                }
            }
        };
        ride(order, true);
        order.push((
            span,
            PieceKind::Character {
                figure: Figure { at, shadow, key },
                chair: chair.map(|(_, at)| at),
                body: Span::new(top.x, top.y, w, h + hair, 0),
            },
        ));
        ride(order, false);
        let badge =
            crate::display::Badge::new((anchor, layout.text_area()), agent, &namesakes, theme);
        let run = badge.run();
        badges.push(badge);
        order.push((
            topmost_span(badge_plate(&run, pen), pen),
            PieceKind::Text { run },
        ));
    }
    carried
}

fn riders(
    c: &crate::sim::CharacterPlacement,
    key: &crate::character::CharacterKey,
    brow: Option<crate::display::effects::Brow>,
    scale: RenderScale,
    inks: crate::effects::look::Inks,
) -> Vec<crate::display::effects::Riding> {
    let pen =
        Pen::new(scale, key.frame.density).expect("`densest` picks a density dividing `scale`");
    c.effects
        .iter()
        .map(|&effect| crate::display::effects::Riding {
            effect,
            brow,
            pen,
            inks,
        })
        .collect()
}

/// A figure's piece: its drawn bounds, sorted on `depth` — the sim's own sort row,
/// which neither breath nor the sit arc moves, so a person never flips against a
/// neighbour mid-breath. A back-turned sitter and their chair are one piece,
/// bounding the chair's whole box too.
fn occupant_span(body: Span, depth: u16, chair: Option<Span>) -> Span {
    let body = body.with_depth(depth).with_layer(Layer::Character);
    match chair {
        Some(chair) => Span {
            x0: body.x0.min(chair.x0),
            x1: body.x1.max(chair.x1),
            y0: body.y0.min(chair.y0),
            y1: body.y1.max(chair.y1),
            depth: body.depth.max(chair.depth),
            layer: Layer::Character,
        },
        None => body,
    }
}

/// Queue one sofa body, sorted with its sitters at `tie`: the front view, or
/// the `back_view` ([`PackPiece::MeetingSofaNorth`]) as two bands, the seat under
/// its sitter and the backrest over their lap ([`NORTH_SOFA_SEAT_ROWS`]).
///
/// NOT `back_couch`: the pack documents that as a character seen from behind, so
/// it would draw a headless torso where the couch belongs.
fn push_sofa(
    order: &mut Vec<(Span, PieceKind)>,
    pack: &OfficeArt,
    at: crate::layout::Point,
    back_view: bool,
    tie: Tie,
) {
    let sitters = crate::sim::seat::sofa_sitter_sort_row(at);
    if back_view {
        let (w, h) = art_size(pack, PackPiece::MeetingSofaNorth);
        let tl = crate::layout::anchored_top_left(crate::layout::Pivot::Center, at, w, h);
        let split = NORTH_SOFA_SEAT_ROWS.min(h);
        let band = |rows| PieceKind::PropBand {
            at,
            sprite: PackPiece::MeetingSofaNorth,
            rows,
        };
        // Its own south edge lies rows north of where the sofa stands, where a
        // table in a short room would tie it and paint over it.
        let seat = Span::new(tl.x, tl.y, w, split, 0).with_depth(sitters);
        order.push((seat, band((0, split))));
        order.push((
            Span::new(tl.x, tl.y + split, w, h - split, 0).with_layer(Layer::from(tie)),
            band((split, h)),
        ));
        return;
    }
    let (w, h) = art_size(pack, PackPiece::MeetingSofa);
    let span = piece_span(crate::layout::Pivot::Center, at, w, h, 0)
        .with_depth(sitters)
        .with_layer(Layer::from(tie));
    order.push((
        span,
        PieceKind::Prop {
            at,
            art: Art {
                sprite: PackPiece::MeetingSofa,
                frame: 0,
                flip: Flip::None,
            },
        },
    ));
}

/// Queue every room wall's [sort bands](crate::layout::WallPiece::sort_bands) as
/// pieces: the long-object case [`crate::display::order`] documents.
fn wall_segments(
    layout: &SceneLayout,
    trim: crate::glass::WallTrim,
    order: &mut Vec<(Span, PieceKind)>,
) {
    for &piece in &layout.wall_pieces {
        let (at, size) = piece.visual();
        for (rows, depth) in piece.sort_bands() {
            order.push((
                Span::new(at.x, rows.start, size.w, rows.end - rows.start, 0)
                    .with_depth(depth)
                    .with_layer(Layer::Over),
                PieceKind::WallSeg {
                    piece,
                    rows: (rows.start, rows.end),
                    trim,
                },
            ));
        }
    }
}

/// A piece's bounds, as [`Span::new`] builds them from its sprite's box.
/// Anchoring goes through [`crate::layout::anchored_top_left`], the same function
/// the walkable mask and the classic painter use.
fn piece_span(
    pivot: crate::layout::Pivot,
    pos: crate::layout::Point,
    w: u16,
    h: u16,
    below: u16,
) -> Span {
    let tl = crate::layout::anchored_top_left(pivot, pos, w, h);
    Span::new(tl.x, tl.y, w, h, below)
}

/// Frame 0's LOGICAL size: the size the sort space lays a static piece out in,
/// whichever density it is drawn from. An animated figure sizes from the frame
/// it draws (`push_characters`).
pub(crate) fn art_size(pack: &OfficeArt, sprite: PackPiece) -> (u16, u16) {
    crate::pack::densest_frame(pack, sprite, 0, RenderScale::ONE).logical
}

/// Rows of front face derived under a top-down desk: its thickness.
pub(crate) fn desk_front_h() -> u16 {
    (DESK_H * DESK_FRONT_NUMER / DESK_FRONT_DENOM).max(1)
}

/// Queue each window as a piece at the very back of the order: what its glass
/// looks out on under `weather` on the pen's art grid, resolved when the list
/// is built, so the view changes with the sky, the weather and the city's
/// lights without touching the backdrop.
pub(crate) fn push_windows(
    office: Office<'_>,
    moment: &Moment,
    weather: &GlassWeather,
    order: &mut Vec<(Span, PieceKind)>,
    outside: &mut crate::outside::OutsideCache,
) {
    let Office {
        layout,
        pack,
        theme,
        scale,
    } = office;
    let density = Pen::for_pack(scale, pack).density();
    let wall = crate::outside::Wall::of(layout);
    let views = outside.views(moment, pack, theme, wall, density, *weather);
    let rows = crate::layout::window_rows(layout.wall_band_h());
    // The bolt lights the glass and all it shows, over the weather on it.
    let bolt = crate::display::light::bolt_steps(&moment.sky);
    let mut bolt_lift = crate::dither::Stepped::new(bolt as i8);
    for (bay, mut view) in views {
        if bolt > 0 {
            std::sync::Arc::make_mut(&mut view).paint(|_, c| bolt_lift.of(c));
        }
        order.push((
            Span::new(bay.x, rows.start, bay.w, rows.end - rows.start, 0).with_depth(0),
            PieceKind::Window {
                view,
                frame: theme.surface.window_frame,
            },
        ));
    }
}

/// The classic placement's top-left, unchanged: the seat side is a per-desk layout
/// fact, so an override here would make the two profiles disagree about which
/// side of its desk half the office sits on.
fn cutaway_top_left(c: &crate::sim::CharacterPlacement) -> crate::layout::Point {
    c.top_left
}

#[cfg(test)]
pub(crate) mod tests;
