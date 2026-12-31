//! Ratatui widget paint functions.

mod appearance;
mod connection;
mod dashboard;
mod footer;
mod help;
mod panel;
mod tooltip;
mod version_popup;
mod welcome;

pub(crate) use appearance::paint_appearance;
pub(crate) use connection::{fmt_age, paint_connection_panel};
pub(crate) use dashboard::paint_dashboard;
pub(crate) use footer::footer_context;
pub(crate) use footer::paint_footer;
pub(crate) use help::{Shortcut, paint_help_overlay, shortcut};
pub(crate) use panel::{Overflow, Panel, PanelGeometry};
pub(crate) use tooltip::{TooltipAt, paint_host_text, paint_tooltip, star_area};
pub(crate) use version_popup::{paint_version_popup, release_url, version_popup_url_rect};
pub(crate) use welcome::{paint_welcome, rows_shown_after};

use std::time::SystemTime;

use pixtuoid_scene::badge::BADGE_MARKER;
use pixtuoid_scene::sprite::Rgb;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::widgets::{Block, Clear};

use pixtuoid_scene::display::Icon;
use pixtuoid_scene::display::cells::{CARD_SHADOW, CellGrid};
use pixtuoid_scene::display::text::{cells, clusters, fitting, truncate};
use pixtuoid_scene::theme::Theme;

pub(crate) fn to_color(c: Rgb) -> Color {
    Color::Rgb(c.r, c.g, c.b)
}

/// Write `grid` into `buf` with its top-left at `at`, only where it falls in
/// `clip`: screen text as terminal cells. The cells a wide cluster covers are
/// reset, as ratatui's own `Buffer::set_stringn` leaves them
/// (<https://github.com/ratatui/ratatui/blob/ratatui-core-v0.1.2/ratatui-core/src/buffer/buffer.rs#L363-L367>).
pub(crate) fn put_grid(
    buf: &mut ratatui::buffer::Buffer,
    grid: &CellGrid,
    at: (u16, u16),
    clip: Rect,
) {
    let clip = clip.intersection(buf.area);
    for gy in 0..grid.height() {
        for gx in 0..grid.width() {
            let (x, y) = (at.0.saturating_add(gx), at.1.saturating_add(gy));
            let Some(c) = grid.get(gx, gy) else { continue };
            if x < clip.x || y < clip.y || x >= clip.right() || y >= clip.bottom() {
                continue;
            }
            let cell = &mut buf[(x, y)];
            cell.reset();
            if c.symbol.is_empty() {
                continue;
            }
            cell.set_symbol(&c.symbol);
            if let Some(fg) = c.fg {
                cell.fg = to_color(fg);
            }
            if let Some(bg) = c.bg {
                cell.bg = to_color(bg);
            }
            if c.bold {
                cell.modifier.insert(ratatui::style::Modifier::BOLD);
            }
        }
    }
}

/// `area`'s cells of `buf` as a [`CellGrid`], `put_grid`'s inverse: what a
/// painter with no terminal draws the same cells from. A colour the terminal
/// picks (`Reset`, `Indexed`) reads as the painter's own, a reversed cell as its
/// two colours swapped, and a cell a wide cluster covers, which ratatui resets
/// (`put_grid`), as [`CellGrid::put`] writes it: empty, in the cluster's
/// colours.
pub fn grid_of(buf: &ratatui::buffer::Buffer, area: Rect) -> CellGrid {
    use pixtuoid_scene::display::cells::GridCell;
    let area = area.intersection(buf.area);
    let mut grid = CellGrid::new(area.width, area.height);
    for y in 0..area.height {
        let mut wide: Option<(GridCell, u16)> = None;
        for x in 0..area.width {
            let cell = match wide.take() {
                Some((covering, left)) => {
                    let covered = GridCell {
                        symbol: String::new(),
                        ..covering.clone()
                    };
                    if left > 1 {
                        wide = Some((covering, left - 1));
                    }
                    covered
                }
                None => {
                    use ratatui::style::Modifier;
                    let at = &buf[(area.x + x, area.y + y)];
                    let (fg, bg) = if at.modifier.contains(Modifier::REVERSED) {
                        (at.bg, at.fg)
                    } else {
                        (at.fg, at.bg)
                    };
                    let read = GridCell {
                        symbol: at.symbol().to_owned(),
                        fg: rgb_of(fg),
                        bg: rgb_of(bg),
                        bold: at.modifier.contains(Modifier::BOLD),
                    };
                    let extra = cells(at.symbol()).saturating_sub(1);
                    if extra > 0 {
                        wide = Some((read.clone(), extra));
                    }
                    read
                }
            };
            grid.set((x, y), cell);
        }
    }
    grid
}

/// The colour a cell's `c` names, `None` where the terminal picks it.
fn rgb_of(c: Color) -> Option<Rgb> {
    let rgb = |r, g, b| Some(Rgb { r, g, b });
    match c {
        Color::Rgb(r, g, b) => rgb(r, g, b),
        // The named colours at xterm's defaults (`XTerm-col.ad`, color0-15).
        Color::Black => rgb(0, 0, 0),
        Color::Red => rgb(205, 0, 0),
        Color::Green => rgb(0, 205, 0),
        Color::Yellow => rgb(205, 205, 0),
        Color::Blue => rgb(0, 0, 238),
        Color::Magenta => rgb(205, 0, 205),
        Color::Cyan => rgb(0, 205, 205),
        Color::Gray => rgb(229, 229, 229),
        Color::DarkGray => rgb(127, 127, 127),
        Color::LightRed => rgb(255, 0, 0),
        Color::LightGreen => rgb(0, 255, 0),
        Color::LightYellow => rgb(255, 255, 0),
        Color::LightBlue => rgb(92, 92, 255),
        Color::LightMagenta => rgb(255, 0, 255),
        Color::LightCyan => rgb(0, 255, 255),
        Color::White => rgb(255, 255, 255),
        Color::Reset | Color::Indexed(_) => None,
    }
}

/// How far the shadow silhouette is offset down-and-right of the card, in cells — what
/// makes it read as a cast box-shadow (the card floats above it) rather than an outline.
const SHADOW_OFFSET: u16 = 1;

/// An `Rgb` color under `dim`; a named one is the terminal's, so it stays.
fn dim_color(c: Color, dim: pixtuoid_scene::look::Dim) -> Color {
    match c {
        Color::Rgb(r, g, b) => {
            let pixtuoid_scene::sprite::Rgb { r, g, b } =
                dim.of(pixtuoid_scene::sprite::Rgb { r, g, b });
            Color::Rgb(r, g, b)
        }
        other => other,
    }
}

/// Darken the cell at `(x, y)` by the uniform [`CARD_SHADOW`], if it is a real `Rgb` and
/// inside `bounds`. Half-block office cells carry a real RGB on BOTH `fg` (top sub-pixel)
/// and `bg` (bottom sub-pixel), so a clean shadow darkens both — ratatui's own
/// `Block::shadow` tints bg-only and smears over the pixel art. With `top_half_only`,
/// darkens only the upper half-block sub-pixel (`fg`) and leaves the lower one lit — a
/// 1px-tall line.
fn dim_cell(f: &mut ratatui::Frame<'_>, x: u16, y: u16, bounds: Rect, top_half_only: bool) {
    if x < bounds.x || y < bounds.y || x >= bounds.right() || y >= bounds.bottom() {
        return;
    }
    let cell = &mut f.buffer_mut()[(x, y)];
    let shadow = pixtuoid_scene::look::Dim::from_brightness(CARD_SHADOW);
    cell.fg = dim_color(cell.fg, shadow);
    if !top_half_only {
        cell.bg = dim_color(cell.bg, shadow);
    }
}

/// Blank the half that `area` leaves of each wide character its edges cut in
/// two, in the character's own colours, before `area` is written.
fn blank_cut_halves(buf: &mut ratatui::buffer::Buffer, area: Rect) {
    let (before, after) = (area.x.wrapping_sub(1), area.right());
    for y in area.top()..area.bottom() {
        // Each character that may cross an edge, with the half outside.
        for (wide, outside) in [
            // Left whole, it would have ratatui's diff skip its second cell,
            // the first of `area`
            // (https://github.com/ratatui/ratatui/blob/ratatui-core-v0.1.2/ratatui-core/src/buffer/diff.rs#L150-L173).
            (before, before),
            // Its second cell, bare once `area` covers the first, holds no
            // colour: writing the character reset it
            // (https://github.com/ratatui/ratatui/blob/ratatui-core-v0.1.2/ratatui-core/src/buffer/buffer.rs#L363-L367).
            (after.wrapping_sub(1), after),
        ] {
            let style = match buf.cell((wide, y)) {
                Some(c) if cells(c.symbol()) > 1 => c.style(),
                _ => continue,
            };
            if let Some(half) = buf.cell_mut((outside, y)) {
                half.set_symbol(" ").set_style(style);
            }
        }
    }
}

/// Cast a flat, single-color drop shadow: the card's own silhouette darkened by one
/// uniform [`CARD_SHADOW`] and offset `SHADOW_OFFSET` cells down-and-right. The
/// bottom-most row of the silhouette is rendered TOP-HALF only, so the bottom shadow
/// reads as a 1px contact line instead of a full 2px cell.
///
/// Clipped to `scene_rect`, NOT the frame: the footer is painted before every card and
/// the bottom band dims `fg` only, so a band reaching that row repaints the live quit hint
/// over its still-lit bg. Keeping the card BODY off the footer
/// (`panel::RESERVED_FOOTER_ROWS`) is only half the rule — the silhouette is offset a row
/// further DOWN.
fn cast_drop_shadow(f: &mut ratatui::Frame<'_>, area: Rect) {
    let bounds = crate::panels::scene_rect(f.area());
    let sx = area.x.saturating_add(SHADOW_OFFSET);
    let sy = area.y.saturating_add(SHADOW_OFFSET);
    let last_row = sy.saturating_add(area.height.saturating_sub(1));
    for y in sy..sy.saturating_add(area.height) {
        let top_half_only = y == last_row;
        for x in sx..sx.saturating_add(area.width) {
            dim_cell(f, x, y, bounds, top_half_only);
        }
    }
}

/// Paint the shared backing for a borderless modal card over `area`: drop shadow,
/// [`blank_cut_halves`], `Clear`, then a solid `tooltip_bg` fill. Tooltips take the same
/// first two steps and fill themselves in `Tooltip::card`.
fn paint_card_backing(f: &mut ratatui::Frame<'_>, area: Rect, theme: &Theme) {
    cast_drop_shadow(f, area);
    blank_cut_halves(f.buffer_mut(), area);
    f.render_widget(Clear, area);
    f.render_widget(
        Block::default().style(Style::default().bg(to_color(theme.ui.tooltip_bg))),
        area,
    );
}

/// The cells of a [`source_tag`]: its marker and its two letters.
const SOURCE_TAG_W: usize = 1 + "cc".len();

/// A row's source: a [`BADGE_MARKER`] in the source's hue, which may fall
/// below text contrast, then its two letters in the panel's text ink. Never
/// REVERSED on a selected row, so the marker keeps the ground it reads on.
fn source_tag(prefix: &str, theme: &Theme) -> [ratatui::text::Span<'static>; 2] {
    let ink = |rgb| Style::default().fg(to_color(rgb));
    [
        ratatui::text::Span::styled(BADGE_MARKER.to_string(), ink(theme.source_hue(prefix))),
        ratatui::text::Span::styled(format!("{prefix:<2}"), ink(theme.ui.tooltip_text)),
    ]
}

/// A list row's cursor cell: [`Icon::Pointer`] on the selected row, else
/// blank.
fn cursor(is_selected: bool) -> &'static str {
    if is_selected {
        Icon::Pointer.terminal()
    } else {
        " "
    }
}

/// A key hint's up and down arrows.
fn up_down() -> String {
    [Icon::ArrowUp, Icon::ArrowDown]
        .map(Icon::terminal)
        .concat()
}

/// A key hint's left and right arrows.
fn left_right() -> String {
    [Icon::ArrowLeft, Icon::ArrowRight]
        .map(Icon::terminal)
        .concat()
}

/// How a panel word-wraps its prose to `width` columns. Named, not defaulted:
/// `Options::new` takes OptimalFit under textwrap's `smawk` feature and Unicode
/// breaks under `unicode-linebreak` (0.16.4 `src/options.rs:97-98`), which
/// feature unification can turn on.
fn wrap_options(width: usize) -> textwrap::Options<'static> {
    textwrap::Options::new(width)
        .wrap_algorithm(textwrap::WrapAlgorithm::FirstFit)
        .word_separator(textwrap::WordSeparator::AsciiSpace)
}

/// Time (ms) the marquee dwells on each character while scrolling.
const MARQUEE_MS_PER_CHAR: u64 = 150;
/// Time (ms) the marquee holds at each end (head / tail) before reversing.
const MARQUEE_END_PAUSE_MS: u64 = 1200;

/// Visible window of `s` for a ping-pong auto-scrolling field `width` columns wide,
/// at time `now`. If `s` fits, it is returned unchanged. Otherwise it bounces — hold head
/// → scroll to tail → hold tail → scroll back — purely as a function of `now`, with NO
/// per-frame state, so two painters can call it freely. Unlike `truncate` it emits NO
/// `…` — the motion signals "more".
fn marquee_window(s: &str, width: usize, now: SystemTime) -> String {
    if usize::from(cells(s)) <= width {
        return s.to_string();
    }
    if width == 0 {
        return String::new();
    }
    let clusters: Vec<_> = clusters(s).collect();
    let max_off = clusters.len() - fitting(clusters.iter().rev().copied(), width).count(); // >= 1
    let scroll_ms = max_off as u64 * MARQUEE_MS_PER_CHAR; // >= MARQUEE_MS_PER_CHAR
    let pause = MARQUEE_END_PAUSE_MS;
    let cycle = 2 * pause + 2 * scroll_ms; // > 0
    let elapsed = now
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let phase = elapsed % cycle;
    let off = if phase < pause {
        0 // hold head
    } else if phase < pause + scroll_ms {
        (((phase - pause) / MARQUEE_MS_PER_CHAR) as usize).min(max_off) // scroll out
    } else if phase < 2 * pause + scroll_ms {
        max_off // hold tail
    } else {
        let back = (phase - (2 * pause + scroll_ms)) / MARQUEE_MS_PER_CHAR;
        max_off.saturating_sub(back as usize) // scroll back
    };
    fitting(clusters[off..].iter().copied(), width).collect()
}

/// The focused (selected) row auto-scrolls overflowing text via ping-pong; every other
/// row stays statically `…`-truncated. Both honor the same `width` contract, so the
/// caller's fixed-width padding is unchanged.
fn marquee_or_truncate(s: &str, width: usize, selected: bool, now: SystemTime) -> String {
    if selected {
        marquee_window(s, width, now)
    } else {
        truncate(s, width)
    }
}

/// `s` padded to `width` cells. `format!`'s `{:<N}` counts chars
/// (<https://github.com/rust-lang/rust/blob/1.100.1/library/core/src/fmt/mod.rs#L1930-L1938>),
/// and a wide one takes two cells.
fn pad(mut s: String, width: usize) -> String {
    let short = width.saturating_sub(cells(&s).into());
    s.extend(std::iter::repeat_n(' ', short));
    s
}

#[cfg(test)]
mod tests;
