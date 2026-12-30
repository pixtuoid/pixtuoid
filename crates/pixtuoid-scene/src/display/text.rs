//! Text as the display list lays it out: a grapheme cluster takes the cells
//! ratatui's buffer writes for it, each `ADVANCE` art pixels wide on a line
//! `LINE_H` tall. At the pack's 4x art a cell is one logical column, the
//! classic badge's terminal column. The rasterizer's font draws into these
//! cells.

use crate::sprite::Rgb;
use pixtuoid_core::{AgentId, AgentSlot};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::display::Icon;
use crate::display::cells::{CellMap, CellRect};
use crate::display::pen::ArtPx;
use crate::layout::{Bounds, Point};
use crate::theme::Theme;

/// A glyph's width in art pixels, its cell less the gap.
pub(crate) const GLYPH_W: u16 = 3;
/// A cell's width in art pixels: one glyph and its gap.
pub(crate) const ADVANCE: u16 = GLYPH_W + 1;
/// The row above the capitals, which only a lowercase letter's tall accent
/// (`ã`, `å`) inks: an accented capital keeps to the capitals' rows.
pub(crate) const ACCENT_ROWS: u16 = 1;
/// Fusion Pixel 8px's capital height in art pixels.
pub(crate) const CAP_H: u16 = 6;
/// A line's height in art pixels: the accent rows, the capitals, and a row for
/// descenders, Fusion Pixel 8px's own box. Pinned to `fusion-pixel-8px.bin`'s header.
pub(crate) const LINE_H: u16 = ACCENT_ROWS + CAP_H + 1;

/// `text`'s width in art pixels, from its first ink column to its last: its
/// last cell's gap column is ink only when [`fills_cell`].
pub(crate) fn width(text: &str) -> ArtPx {
    let joins = clusters(text)
        .last()
        .is_some_and(|(cluster, _)| cluster.chars().all(fills_cell));
    let advance = advance(text).0;
    ArtPx(if joins {
        advance
    } else {
        advance.saturating_sub(1)
    })
}

/// Whether `c` is one of the light box-drawing lines or block elements the
/// cutaway draws to its cell's edges so neighbours join; every other glyph
/// leaves its cell's last column as the gap.
pub(crate) fn fills_cell(c: char) -> bool {
    matches!(
        c,
        '\u{2500}'
            | '\u{2502}'
            | '\u{250c}'
            | '\u{2510}'
            | '\u{2514}'
            | '\u{2518}'
            | '\u{251c}'
            | '\u{2524}'
            | '\u{252c}'
            | '\u{2534}'
            | '\u{253c}'
            | '\u{256d}'..='\u{2570}'
            | '\u{2574}'..='\u{2577}'
            | '\u{2580}'..='\u{259f}'
    )
}

/// Art pixels from a run's left edge to where a run `n` cells on starts.
pub(crate) fn columns(n: u16) -> ArtPx {
    ArtPx(n.saturating_mul(ADVANCE))
}

/// The cells `cluster` takes on a terminal: ratatui-core 0.1.2 writes none
/// for one holding a control (`Buffer::set_stringn`,
/// <https://github.com/ratatui/ratatui/blob/ratatui-core-v0.1.2/ratatui-core/src/buffer/buffer.rs#L351>)
/// and else its `unicode-width` plus one per halfwidth (semi-)voiced sound mark
/// (`CellWidth for str`,
/// <https://github.com/ratatui/ratatui/blob/ratatui-core-v0.1.2/ratatui-core/src/buffer/cell_width.rs#L42-L43>).
fn cluster_cells(cluster: &str) -> u16 {
    if cluster.contains(char::is_control) {
        return 0;
    }
    let marks = cluster
        .chars()
        .filter(|c| HALFWIDTH_SOUND_MARKS.contains(c))
        .count();
    u16::try_from(cluster.width() + marks).unwrap_or(u16::MAX)
}

/// U+FF9E and U+FF9F, which `unicode-width` gives no width but a terminal
/// draws in a cell of their own (ratatui-core's `count_halfwidth_sound_marks`,
/// <https://github.com/ratatui/ratatui/blob/ratatui-core-v0.1.2/ratatui-core/src/buffer/cell_width.rs#L48-L75>).
const HALFWIDTH_SOUND_MARKS: [char; 2] = ['\u{ff9e}', '\u{ff9f}'];

/// Each grapheme cluster of `text` that takes a cell, and the cells it takes.
pub fn clusters(text: &str) -> impl Iterator<Item = (&str, u16)> {
    text.graphemes(true)
        .map(|cluster| (cluster, cluster_cells(cluster)))
        .filter(|&(_, n)| n > 0)
}

/// The cells `text` takes, the one width every run of it is laid out by.
pub fn cells(text: &str) -> u16 {
    clusters(text).fold(0, |sum, (_, n)| sum.saturating_add(n))
}

/// `text` on one line, each inner run of whitespace one space and its ends
/// trimmed: a cell draws no control, so a tool detail's line break or tab
/// would run its words together.
pub fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// As many of `clusters`, from the first on, as `width` cells hold.
pub fn fitting<'a>(
    clusters: impl Iterator<Item = (&'a str, u16)>,
    width: usize,
) -> impl Iterator<Item = &'a str> {
    clusters
        .scan(0, |used, (cluster, n)| {
            *used += usize::from(n);
            Some((cluster, *used))
        })
        .take_while(move |&(_, used)| used <= width)
        .map(|(cluster, _)| cluster)
}

/// `s` in at most `max` cells, its end a `…` where it is cut. The `…` is
/// INCLUDED in the budget, unlike `decoder::ellipsize`, which excludes it (N+1).
pub fn truncate(s: &str, max: usize) -> String {
    if usize::from(cells(s)) <= max {
        return s.to_string();
    }
    if max == 0 {
        return String::new();
    }
    fitting(clusters(s), max - 1).chain(["\u{2026}"]).collect()
}

/// [`truncate`] from the start: a path's end is what names it.
pub fn truncate_start(s: &str, max: usize) -> String {
    if usize::from(cells(s)) <= max {
        return s.to_string();
    }
    if max == 0 {
        return String::new();
    }
    let clusters: Vec<_> = clusters(s).collect();
    let kept = fitting(clusters.iter().rev().copied(), max - 1).count();
    let tail = &clusters[clusters.len() - kept..];
    std::iter::once("\u{2026}")
        .chain(tail.iter().map(|&(cluster, _)| cluster))
        .collect()
}

/// [`truncate`] for a row of `runs` laid left to right: every row of a panel or
/// a card passes through it, so none is cut with no mark. Blanks alone past the
/// edge lose nothing, and get none.
pub fn truncate_row<'a>(runs: impl IntoIterator<Item = &'a mut String>, max: usize) {
    let runs: Vec<_> = runs.into_iter().collect();
    let text: String = runs.iter().map(|run| run.as_str()).collect();
    let cut = usize::from(cells(text.trim_end())) > max;
    let mut room = max;
    for run in runs {
        let w = usize::from(cells(run));
        if w < room || (w == room && !cut) {
            room -= w;
            continue;
        }
        let mark = if cut && room > 0 { "\u{2026}" } else { "" };
        let kept = room - usize::from(cells(mark));
        *run = fitting(clusters(run), kept).chain([mark]).collect();
        room = 0;
    }
}

/// [`columns`] past all of `text`: where the run after it starts.
pub(crate) fn advance(text: &str) -> ArtPx {
    columns(cells(text))
}

/// Logical rows between a badge's anchor and the line it sits on.
pub(crate) const LABEL_GAP: u16 = 2;

/// Logical rows a chitchat bubble's anchor rides over its speaker's badge's: a
/// cell row clear of the badge.
const BUBBLE_LIFT: u16 = 2 * crate::layout::CELL_ROWS;

/// How far the floor indicator's arrow with no floor its way sinks into the
/// plate. The pixel painters draw it with the lit arrow's art, so ink alone
/// tells the two apart.
const UNLIT_ARROW: f32 = 0.5;

/// What shows of a run's box `len` long on one axis, set to start at `start`
/// and kept to `area` there: moved off the area's near edge, and cut at its
/// far one, so it starts where the run is set and may end short, or empty.
pub(crate) fn kept(start: u16, len: u16, area: std::ops::Range<u16>) -> std::ops::Range<u16> {
    let start = start.max(area.start);
    start..start.saturating_add(len).min(area.end).max(start)
}

/// One line of text a frame shows: its spans laid end to end. Its inks are
/// resolved, so a painter reads no theme for it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TextRun {
    /// The logical point it is placed by, as `align` says.
    pub at: Point,
    /// How many rows under `at`'s it lies, on the grid it is written on: with a
    /// point each, the wall board's lines would round to that grid one by one,
    /// and land on one row or skip one.
    pub below: u16,
    /// Where `at` lies on its line.
    pub align: Align,
    /// The area it keeps to: inside the insets, open past a side none covers.
    pub within: Bounds,
    /// Its spans, in reading order.
    pub spans: Vec<TextSpan>,
    /// The fill behind it. A wall board's line has the sign's color as the
    /// frame draws it, since a terminal painter puts no image under a cell of
    /// text.
    pub plate: Rgb,
    /// A ring round a badge's text, inside its plate, in this ink.
    pub ring: Option<Rgb>,
    /// What it labels.
    pub role: TextRole,
}

/// A stretch of a [`TextRun`] in one ink.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TextSpan {
    /// What it shows.
    pub content: Content,
    /// Its colour.
    pub ink: Rgb,
}

impl TextSpan {
    /// `text` in `ink`.
    pub fn new(text: impl Into<String>, ink: Rgb) -> Self {
        Self {
            content: Content::Text(text.into()),
            ink,
        }
    }

    /// It as a terminal writes it: [`Content::text`].
    pub fn text(&self) -> &str {
        self.content.text()
    }
}

/// What a stretch of text shows: characters, or an icon, which takes the
/// cells its terminal glyph does.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Content {
    Text(String),
    Icon(super::Icon),
}

impl Content {
    /// It as a terminal writes it: an icon as its glyph.
    pub(crate) fn text(&self) -> &str {
        match self {
            Self::Text(text) => text,
            Self::Icon(icon) => icon.terminal(),
        }
    }
}

/// An agent's name badge: its name in its tone on the badge plate, marked in
/// the source's hue, centred `LABEL_GAP` rows over `at`. A terminal marks it
/// with a [`BADGE_MARKER`](crate::badge::BADGE_MARKER) before the name, a
/// pixel painter with a ring round it. Its parts are fields,
/// so a painter reads them instead of a run's spans by position.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Badge {
    /// Whose badge it is.
    pub agent: AgentId,
    /// The point it hangs over, its sprite's top-centre.
    pub at: Point,
    /// What it is kept to, as [`TextRun::within`].
    pub within: Bounds,
    /// The marker's ink.
    pub marker: Rgb,
    /// The name, in its ink.
    pub name: TextSpan,
    /// The fill behind it.
    pub plate: Rgb,
}

impl Badge {
    /// `agent`'s badge over `anchor`, kept to `within`.
    pub(crate) fn new(
        (anchor, within): (Point, Bounds),
        agent: &AgentSlot,
        namesakes: &crate::nameplate::Namesakes<'_>,
        theme: &Theme,
    ) -> Self {
        let name = namesakes.nameplate(agent);
        let ink = crate::badge::badge_ink(agent, theme);
        Self {
            agent: agent.agent_id,
            at: anchor,
            within,
            marker: ink.marker,
            name: TextSpan::new(crate::badge::badge_text(&name), ink.name),
            plate: crate::badge::badge_plate_colour(theme),
        }
    }

    /// It as a pixel painter's run: the name on the plate, the marker its
    /// [`ring`](TextRun::ring).
    pub(crate) fn run(&self) -> TextRun {
        TextRun {
            at: self.at,
            below: 0,
            align: Align::Over,
            within: self.within,
            spans: vec![self.name.clone()],
            plate: self.plate,
            ring: Some(self.marker),
            role: TextRole::Badge(self.agent),
        }
    }

    /// The cells of `map` a line `w` cells wide takes over its anchor.
    pub fn line_at(&self, w: u16, map: CellMap) -> CellRect {
        line_at((self.at, 0, Align::Over), w, map, self.within)
    }
}

/// The world text a host sets over a frame in its own font, in paint order:
/// the badges, each bubble over them, then the signs over every badge and
/// bubble.
#[derive(Debug, Clone, Copy)]
pub struct HostText<'a> {
    /// Each drawn agent's badge.
    pub badges: &'a [Badge],
    /// Each chitchat bubble, hung over its speaker's badge.
    pub bubbles: &'a [TextRun],
    /// The wall board's lines and the floor indicator.
    pub signs: &'a [TextRun],
    /// The dim of the frame it is set over, which it takes too.
    pub dim: crate::look::Dim,
}

/// A frame's [`HostText`], held.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct HostRuns {
    pub(crate) badges: std::sync::Arc<[Badge]>,
    pub(crate) bubbles: Vec<TextRun>,
    pub(crate) signs: Vec<TextRun>,
}

impl HostRuns {
    /// Its text, set over a frame under `dim`.
    pub(crate) fn view(&self, dim: crate::look::Dim) -> HostText<'_> {
        HostText {
            badges: &self.badges,
            bubbles: &self.bubbles,
            signs: &self.signs,
            dim,
        }
    }
}

/// Where a [`TextRun`]'s `at` lies on its line, a cell row tall.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Align {
    /// Centred over it, `LABEL_GAP` rows above: a badge over a head.
    Over,
    /// At its top-left, no cell of it starting before.
    Left,
    /// At its top-right, no cell of it ending past.
    Right,
    /// At its top-centre.
    Centre,
}

/// What a [`TextRun`] labels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TextRole {
    /// An agent's name badge.
    Badge(AgentId),
    /// The wall board's brand.
    Brand,
    /// The wall board's star: a link to the repo.
    Star,
    /// A line of the wall board's mood or context.
    Board,
    /// The floor indicator over the elevator.
    Indicator,
    /// An agent's chitchat bubble.
    Bubble(AgentId),
}

impl TextRun {
    /// Each of `runs` that is set, with where `place` sets it: a run yields
    /// to one before it that it `meets` there, since where the sign holds few
    /// cells the star would write over the brand
    /// (`no_run_overprints_another_on_its_line`). Each painter's grid brings
    /// its own `place` and `meets`.
    pub fn set_first<P>(
        runs: &[TextRun],
        place: impl Fn(&TextRun) -> P,
        meets: impl Fn(&P, &P) -> bool,
    ) -> Vec<(&TextRun, P)> {
        let mut set: Vec<(&TextRun, P)> = Vec::new();
        for run in runs {
            let at = place(run);
            if !set.iter().any(|(_, s)| meets(s, &at)) {
                set.push((run, at));
            }
        }
        set
    }

    /// The floor indicator naming `floor` over `layout`'s elevator: centred on
    /// the door, in the cell over it, on the badge plate, an arrow with no
    /// floor its way dim.
    pub(crate) fn indicator(
        layout: &crate::layout::SceneLayout,
        floor: crate::floor::FloorPlace,
        theme: &Theme,
    ) -> Self {
        let plate = crate::badge::badge_plate_colour(theme);
        let lit = theme.ui.neon_brand;
        let unlit = lit.mix(plate, UNLIT_ARROW);
        let door = layout.door;
        Self {
            at: Point {
                x: door.x + crate::layout::ELEVATOR_W / 2,
                y: crate::layout::floor_indicator_rows(door.y, layout.inner.y).start,
            },
            below: 0,
            align: Align::Centre,
            within: layout.text_area(),
            spans: crate::layout::floor_indicator(floor)
                .into_iter()
                .map(|content| TextSpan {
                    ink: match content {
                        Content::Icon(Icon::NoUp | Icon::NoDown) => unlit,
                        _ => lit,
                    },
                    content,
                })
                .collect(),
            plate,
            ring: None,
            role: TextRole::Indicator,
        }
    }

    /// The room's signs, written on `map`: `board`'s lines on `layout`'s, on
    /// `fill`, then the floor indicator naming `floor` over its elevator.
    pub(crate) fn signs(
        board: &crate::neon_sign::BoardModel,
        (layout, map): (&crate::layout::SceneLayout, CellMap),
        (floor, fill): (crate::floor::FloorPlace, Rgb),
        theme: &Theme,
    ) -> Vec<Self> {
        let mut runs = board.runs(theme, (layout.board(), fill), (layout.text_area(), map));
        runs.push(Self::indicator(layout, floor, theme));
        runs
    }

    /// `bubble` over its speaker's `badge`, in the tooltip's ink on its plate.
    pub(crate) fn bubble(
        bubble: &crate::chitchat::ChitchatBubble,
        badge: &Badge,
        theme: &Theme,
    ) -> Self {
        let Badge { at, within, .. } = *badge;
        Self {
            at: Point {
                x: at.x,
                y: at.y.saturating_sub(BUBBLE_LIFT),
            },
            below: 0,
            align: Align::Over,
            within,
            spans: vec![TextSpan::new(bubble.text, theme.ui.tooltip_text)],
            plate: theme.ui.tooltip_bg,
            ring: None,
            role: TextRole::Bubble(bubble.speaker),
        }
    }

    /// Its spans' text, end to end.
    pub(crate) fn text(&self) -> String {
        self.spans.iter().map(TextSpan::text).collect()
    }

    /// The cells of `map` a line `w` cells wide takes where its align puts
    /// it: the one placement every terminal painter and the star's hit test
    /// read.
    pub fn line_at(&self, w: u16, map: CellMap) -> CellRect {
        line_at((self.at, self.below, self.align), w, map, self.within)
    }

    /// The point the pixel font sets it at: `at`, on the row it lies `below`.
    pub(crate) fn point(&self) -> Point {
        Point {
            y: self.at.y + self.below * crate::layout::CELL_ROWS,
            ..self.at
        }
    }
}

/// The cells of `map` a line `w` cells wide takes, placed by `at` as `align`
/// says, and [`kept`] to the cells wholly inside `within`: `below` rows under
/// the one `at`'s cell lies in, `LABEL_GAP` rows up for [`Align::Over`].
fn line_at(
    (at, below, align): (Point, u16, Align),
    w: u16,
    map: CellMap,
    within: Bounds,
) -> CellRect {
    let anchor = match align {
        Align::Over => Point {
            y: at.y.saturating_sub(LABEL_GAP),
            ..at
        },
        Align::Left | Align::Right | Align::Centre => at,
    };
    let (col, row) = map.cell_of(anchor);
    let [edge, _] = map.cells_inside(Bounds {
        x: at.x,
        y: at.y,
        width: 0,
        height: 0,
    });
    let x = match align {
        // By the edge, since a cell rounded by its middle could lie past it,
        // on the sign's frame.
        Align::Left => edge.start,
        Align::Right => edge.end.saturating_sub(w),
        Align::Over | Align::Centre => col.saturating_sub(w / 2),
    };
    let [cols, rows] = map.cells_inside(within);
    let (cols, rows) = (kept(x, w, cols), kept(row + below, 1, rows));
    CellRect {
        x: cols.start,
        y: rows.start,
        w: cols.end - cols.start,
        h: rows.end - rows.start,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A run's box set before its area moves in whole, one running past the
    /// area's far edge is cut there, and one wholly past it shows nothing.
    #[test]
    fn a_kept_box_moves_in_at_the_near_edge_and_is_cut_at_the_far() {
        assert_eq!(kept(2, 4, 5..20), 5..9, "moved in, whole");
        assert_eq!(kept(17, 6, 5..20), 17..20, "cut at the far edge");
        assert_eq!(kept(25, 3, 5..20), 25..25, "wholly past");
    }

    /// A path cut to its cells keeps its end, a wide character taking two and
    /// a grapheme cluster kept or dropped whole.
    #[test]
    fn a_cut_from_the_start_keeps_the_end() {
        const FAMILY: &str = "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}";
        for (whole, max, cut) in [
            ("/home/app", 9, "/home/app"),
            ("/home/app", 8, "\u{2026}ome/app"),
            ("/\u{65e5}\u{65e5}/app", 8, "\u{2026}\u{65e5}/app"),
            (
                &format!("~/{FAMILY}app"),
                6,
                &format!("\u{2026}{FAMILY}app"),
            ),
            (&format!("~/{FAMILY}app"), 5, "\u{2026}app"),
            ("app", 0, ""),
        ] {
            assert_eq!(truncate_start(whole, max), cut, "{whole} in {max}");
        }
    }

    /// A row of runs keeps to its cells, the run it is cut in ending in a `…`
    /// and those past it empty, a wide character whole or gone; one whose
    /// blanks alone run past them is not cut.
    #[test]
    fn a_row_is_cut_across_its_runs() {
        let cut = |runs: &[&str], max: usize| -> Vec<String> {
            let mut runs: Vec<String> = runs.iter().map(|&run| run.to_owned()).collect();
            truncate_row(&mut runs, max);
            runs
        };
        assert_eq!(cut(&["ab", "cd"], 4), ["ab", "cd"]);
        assert_eq!(cut(&["ab", "cde"], 4), ["ab", "c\u{2026}"]);
        assert_eq!(cut(&["ab", "cd", "e"], 4), ["ab", "c\u{2026}", ""]);
        assert_eq!(cut(&["ab", "cd", "e"], 2), ["a\u{2026}", "", ""]);
        assert_eq!(
            cut(&["ab", "\u{65e5}\u{65e5}"], 5),
            ["ab", "\u{65e5}\u{2026}"]
        );
        assert_eq!(cut(&["ab", "\u{65e5}\u{65e5}"], 4), ["ab", "\u{2026}"]);
        assert_eq!(cut(&["ab", "cd  ", " "], 5), ["ab", "cd ", ""]);
        assert_eq!(cut(&["ab", "  ", "c"], 4), ["ab", " \u{2026}", ""]);
        assert_eq!(cut(&["ab"], 0), [""]);
    }

    /// The indicator's arrow is dim where no floor is its way: both lit
    /// between floors, the down arrow out on the ground floor, the up one on
    /// the top.
    #[test]
    fn an_arrow_with_no_floor_its_way_is_dim() {
        use palette::color_difference::Wcag21RelativeContrast as _;
        /// Below this the unlit arrow reads at a glance as the colour beside it.
        const MIN_UNLIT_CONTRAST: f32 = 2.0;
        let layout =
            crate::layout::SceneLayout::compute(crate::layout::Viewport::full(160, 96), None, 0)
                .expect("lays out");
        for theme in crate::theme::ALL_THEMES {
            let arrows = |floor, floors| -> Vec<(Icon, Rgb)> {
                TextRun::indicator(&layout, crate::floor::FloorPlace::at(floor, floors), theme)
                    .spans
                    .into_iter()
                    .filter_map(|s| match s.content {
                        Content::Icon(icon) => Some((icon, s.ink)),
                        Content::Text(_) => None,
                    })
                    .collect()
            };
            let lit = theme.ui.neon_brand;
            let plate = crate::badge::badge_plate_colour(theme);
            let dim = lit.mix(plate, UNLIT_ARROW);
            assert_eq!(arrows(1, 3), [(Icon::Up, lit), (Icon::Down, lit)]);
            assert_eq!(arrows(0, 3), [(Icon::Up, lit), (Icon::NoDown, dim)]);
            assert_eq!(arrows(2, 3), [(Icon::NoUp, dim), (Icon::Down, lit)]);
            assert_eq!(arrows(0, 1), [(Icon::NoUp, dim), (Icon::NoDown, dim)]);
            for (beside, colour) in [("lit one", lit), ("plate", plate)] {
                let contrast = dim.srgb().relative_contrast(colour.srgb());
                assert!(
                    contrast >= MIN_UNLIT_CONTRAST,
                    "{}: the unlit arrow is {contrast:.2}:1 from the {beside}",
                    theme.name
                );
            }
        }
    }

    #[test]
    fn a_run_is_its_advances_less_the_trailing_gap() {
        assert_eq!(width(""), ArtPx(0));
        assert_eq!(width("cc\u{b7}a"), ArtPx(4 * ADVANCE - 1));
    }
}
