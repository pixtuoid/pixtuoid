//! The cutaway through the production render path: what reaches the
//! terminal as escapes, and what the cells show.
use super::*;
use crate::graphics::kitty::PLACEHOLDER;
use crate::graphics::{CellSize, ImageProtocol, cutaway_fit};
use crate::tui::cutaway::TileCutaway;
use pixtuoid_scene::sprite::format::Density;
use std::sync::atomic::{AtomicBool, Ordering};

/// A cell whose natural scale is the bundled art's density, so the image is
/// the density render itself, unscaled.
const CELL: CellSize = CellSize { w: 4, h: 8 };
const TRANSMIT: &str = "\x1b_Ga=T,";
const SIXEL: &str = "\x1bP9;1q";
const ITERM2: &str = "\x1b]1337;File=";

impl Wire {
    /// What arrived since the last take.
    fn take(&self) -> String {
        let bytes = std::mem::take(&mut *self.bytes.lock().expect("lock"));
        String::from_utf8(bytes).expect("escapes are ascii")
    }
}

/// A terminal whose window reports each cell at its `tap`'s [`CellSize`], as
/// a real one's does.
type Window = Tapped<TestBackend, WindowReport>;

/// What a [`Window`] reports beyond its backend.
struct WindowReport {
    cell: CellSize,
    /// A resize under way: the size every read after the first answers, and
    /// the reads so far.
    resizing: Option<(ratatui::layout::Size, std::cell::Cell<u32>)>,
}

impl Window {
    fn new(cols: u16, rows: u16) -> Self {
        Self {
            inner: TestBackend::new(cols, rows),
            tap: WindowReport {
                cell: CELL,
                resizing: None,
            },
        }
    }

    /// Resize to `cols`×`rows`, landing any resize under way.
    fn resize(&mut self, cols: u16, rows: u16) {
        self.inner.resize(cols, rows);
        self.tap.resizing = None;
    }

    /// Shrink the window to `cols`×`rows` as the next frame runs: its first
    /// size read answers the old size, every later one the new, as a SIGWINCH
    /// landing between them does. ratatui's buffers follow the later reads;
    /// [`Self::resize`] lands it on the backend's.
    fn resize_mid_frame(&mut self, cols: u16, rows: u16) {
        self.tap.resizing = Some((
            ratatui::layout::Size::new(cols, rows),
            std::cell::Cell::new(0),
        ));
    }

    /// Zoom the font to `cell`, the window keeping its cells: only the pixels
    /// change.
    fn zoom(&mut self, cell: CellSize) {
        self.tap.cell = cell;
    }
}

impl Tap<TestBackend> for WindowReport {
    fn size(
        &self,
        inner: &TestBackend,
    ) -> Result<ratatui::layout::Size, <TestBackend as ratatui::backend::Backend>::Error> {
        let Some((to, reads)) = &self.resizing else {
            return ratatui::backend::Backend::size(inner);
        };
        if reads.replace(reads.get() + 1) == 0 {
            return ratatui::backend::Backend::size(inner);
        }
        Ok(*to)
    }

    fn window_size(
        &mut self,
        inner: &mut TestBackend,
    ) -> Result<ratatui::backend::WindowSize, <TestBackend as ratatui::backend::Backend>::Error>
    {
        let columns_rows = ratatui::backend::Backend::size(inner)?;
        Ok(ratatui::backend::WindowSize {
            columns_rows,
            pixels: ratatui::layout::Size::new(
                columns_rows.width * self.cell.w,
                columns_rows.height * self.cell.h,
            ),
        })
    }
}

/// [`painter`], its flashes held and its cadence kept on a screen clock the
/// test moves.
fn on_screen(
    cols: u16,
    rows: u16,
    protocol: ImageProtocol,
) -> (
    TuiRenderer<Window>,
    Wire,
    pixtuoid_scene::screen::ManualClock,
) {
    let (mut r, wire) = painter(cols, rows, protocol);
    let screen = pixtuoid_scene::screen::ManualClock::default();
    r.screen = pixtuoid_scene::screen::Screen::on(screen.clock());
    (r, wire, screen)
}

/// Render `scene` at `now`, on the `screen` clock too: no one paused the office.
fn render_at(
    r: &mut TuiRenderer<Window>,
    screen: &pixtuoid_scene::screen::ManualClock,
    scene: &SceneState,
    now: std::time::SystemTime,
) {
    screen.at(now);
    r.render(scene, now).expect("render");
}

/// The plan's fit over a `cols`×`rows` terminal's scene.
fn fit(cols: u16, rows: u16) -> pixtuoid_scene::render_scale::PixelFit {
    let area = crate::tui::renderer::scene_rect(Rect::new(0, 0, cols, rows)).as_size();
    let fit = cutaway_fit(CELL, area, pack_arc().max_density_variant()).expect("fits");
    assert_eq!(fit.upscale(), 1);
    assert_eq!(fit.density(), Density::new(4).expect("nonzero"));
    fit
}

/// [`fit`]'s plan over `route`, its probe's window without pixels.
fn plan(cols: u16, rows: u16, route: crate::graphics::Route) -> crate::graphics::CutawayPlan {
    crate::graphics::CutawayPlan {
        fit: fit(cols, rows),
        route,
        cell: CELL,
        window_cell: None,
        chosen: crate::graphics::Chosen::Answer,
    }
}

/// A renderer painting the cutaway over `protocol` into a `cols`×`rows`
/// terminal.
fn painter(cols: u16, rows: u16, protocol: ImageProtocol) -> (TuiRenderer<Window>, Wire) {
    let (r, wire, _) = armed(cols, rows, protocol, vec![]);
    (r, wire)
}

/// [`painter`], and the flag it sets where the process's would tell the
/// unwind that grid pixels were drawn: its own, so no test leaks into
/// another.
fn armed(
    cols: u16,
    rows: u16,
    protocol: ImageProtocol,
    pets: Vec<PetKind>,
) -> (TuiRenderer<Window>, Wire, &'static AtomicBool) {
    let mut r = TuiRenderer::new(
        Terminal::new(Window::new(cols, rows)).expect("terminal"),
        normal_theme(),
        pets.into_iter()
            .map(pixtuoid_scene::pet::Pet::defaulted)
            .collect(),
        pack_arc(),
    );
    let (wire, in_grid) = (Wire::default(), Box::leak(Box::new(AtomicBool::new(false))));
    // As the TUI does: the transmits land with their frame.
    let out = crate::tui::FrameOut::new(wire.clone(), false);
    r.present_through(out.clone());
    r.set_looks(
        enum_map::EnumMap::default(),
        Some(
            TileCutaway::new(
                plan(cols, rows, crate::graphics::Route::direct(protocol, false)),
                Box::new(out),
            )
            .arming(in_grid),
        ),
        pixtuoid_scene::look::LookKind::Cutaway,
    );
    (r, wire, in_grid)
}

fn kitty(cols: u16, rows: u16) -> (TuiRenderer<Window>, Wire) {
    painter(cols, rows, ImageProtocol::Kitty)
}

fn office() -> SceneState {
    scene_with(vec![idle("/k/0.jsonl", 0, t0())], 16)
}

fn placeholders_in_row(r: &TuiRenderer<Window>, y: u16) -> usize {
    let buf = r.frame_buffer();
    (0..buf.area.width)
        .filter(|&x| buf[(x, y)].symbol().starts_with(PLACEHOLDER))
        .count()
}

/// The last frame's world text alone, painted where the renderer painted it
/// over the image: the only text of the scene's.
fn world_text(r: &TuiRenderer<Window>) -> ratatui::buffer::Buffer {
    let area = r.frame_buffer().area;
    let picture = r.session.picture();
    let text = match &picture {
        Some(pixtuoid_scene::look::Picture::Floor(floor)) => floor.text,
        _ => None,
    }
    .expect("the host sets the world's text");
    let map = r.screen.shown().expect("a frame drawn").geometry().map();
    let mut term = Terminal::new(TestBackend::new(area.width, area.height)).expect("terminal");
    term.draw(|f| {
        let scene = crate::tui::renderer::scene_rect(f.area());
        crate::panels::widgets::paint_host_text(f, text, (scene, map), None);
    })
    .expect("draw");
    term.backend().buffer().clone()
}

/// The scene's cells of `buf` that hold text: any ratatui wrote.
fn text_cells(buf: &ratatui::buffer::Buffer) -> std::collections::BTreeSet<(u16, u16)> {
    let scene = crate::tui::renderer::scene_rect(buf.area);
    scene
        .positions()
        .filter(|&p| buf[p] != ratatui::buffer::Cell::default())
        .map(|p| (p.x, p.y))
        .collect()
}

/// The cells the SIXEL images on `wire` draw, each read back from its cursor
/// move and its raster size in [`CELL`]s.
fn sixel_cells(wire: &str) -> std::collections::BTreeSet<(u16, u16)> {
    let mut cells = std::collections::BTreeSet::new();
    for (at, _) in wire.match_indices(SIXEL) {
        let head = &wire[..at];
        let open = head.rfind("\x1b[").expect("a cursor move");
        let (row, col) = head[open + 2..]
            .strip_suffix('H')
            .and_then(|at| at.split_once(';'))
            .expect("row;col");
        let (row, col): (u16, u16) = (row.parse().expect("row"), col.parse().expect("col"));
        let raster = wire[at + SIXEL.len()..]
            .strip_prefix("\"1;1;")
            .expect("raster attributes");
        let mut px = raster
            .split(|c: char| !c.is_ascii_digit())
            .map(|n| n.parse::<u16>().expect("px"));
        let (w, h) = (px.next().expect("w"), px.next().expect("h"));
        for y in 0..h / CELL.h {
            for x in 0..w / CELL.w {
                cells.insert((col - 1 + x, row - 1 + y));
            }
        }
    }
    cells
}

#[test]
fn the_first_frame_transmits_and_an_identical_one_sends_nothing() {
    let (mut r, wire) = kitty(120, 40);
    let scene = office();
    r.render(&scene, t0()).expect("render");
    assert!(wire.take().contains(TRANSMIT));
    r.render(&scene, t0()).expect("render");
    assert_eq!(wire.take(), "");
}

/// The onboarding's backdrop dims the cutaway: the composed frame darkens
/// under it, its tiles are sent again though nothing else in the office
/// moved, and the world text the terminal sets over it darkens too.
#[test]
fn the_onboarding_dims_the_cutaway_and_sends_its_tiles() {
    use crate::panels::welcome::OnboardingFrame;
    let (mut r, wire) = kitty(120, 40);
    let scene = office();
    let lum = |r: &TuiRenderer<Window>| {
        let picture = r.session.picture().expect("a frame");
        let frame = picture.pixels();
        avg_lum(frame, 0, 0, frame.width(), frame.height())
    };
    r.render(&scene, t0()).expect("render");
    let bright = lum(&r);
    let bright_cells = r.frame_buffer().clone();
    wire.take();
    r.set_frames(
        RenderFrames {
            onboarding: OnboardingFrame {
                open: true,
                dim: pixtuoid_scene::look::Dim::from_brightness(0.4),
                ..OnboardingFrame::default()
            },
            ..RenderFrames::default()
        },
        t0(),
    );
    r.render(&scene, t0()).expect("render");
    let dim = lum(&r);
    assert!(dim < bright * 0.6, "dim={dim} vs bright={bright}");
    assert!(wire.take().contains(TRANSMIT), "the dimmed tiles are sent");
    assert_world_text_dims(
        &bright_cells,
        r.frame_buffer(),
        pixtuoid_scene::look::Dim::from_brightness(0.4),
    );
}

/// A frame encoded across four threads, on any machine, still reaches the
/// wire as one transmit per tile, in the grid's order.
#[test]
fn a_whole_frame_transmits_every_tile_once_in_order() {
    let (mut r, wire) = kitty(120, 40);
    r.cutaway.as_mut().expect("a cutaway").split_across(4);
    r.render(&office(), t0()).expect("render");
    let ids: Vec<u32> = wire
        .take()
        .split(TRANSMIT)
        .skip(1)
        .filter_map(|keys| {
            keys.split(',')
                .find_map(|k| k.strip_prefix("i=")?.parse().ok())
        })
        .collect();
    let first = *ids.first().expect("a transmit");
    assert!(
        ids.len() >= 4 * crate::tui::cutaway::TILES_PER_THREAD,
        "a share for each of the four threads"
    );
    assert_eq!(ids, (first..first + ids.len() as u32).collect::<Vec<_>>());
}

/// Warmed at boot, the first frame shown draws no cloud: every mass of its
/// sky is already cached.
#[test]
fn a_warmed_first_frame_draws_no_cloud() {
    let (mut r, _wire) = kitty(120, 40);
    r.set_weather(pixtuoid_scene::sky::WeatherPolicy::Forced(
        pixtuoid_scene::sky::Weather::Overcast,
    ));
    let scene = office();
    assert!(
        cloud_draws(|| r.warm(&scene, t0())) > 0,
        "warming an overcast sky draws its masses"
    );
    let first = cloud_draws(|| r.render(&scene, t0()).expect("render"));
    assert_eq!(first, 0, "the first frame drew a cloud");
}

/// The cloud rasters `f` draws: the `clouds.draw` spans it opens.
fn cloud_draws(f: impl FnOnce()) -> usize {
    use tracing_subscriber::layer::SubscriberExt;
    #[derive(Clone, Default)]
    struct Count(Arc<std::sync::atomic::AtomicUsize>);
    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Count {
        fn on_new_span(
            &self,
            span: &tracing::span::Attributes<'_>,
            _: &tracing::span::Id,
            _: tracing_subscriber::layer::Context<'_, S>,
        ) {
            if span.metadata().name() == "clouds.draw" {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
    let count = Count::default();
    tracing::subscriber::with_default(tracing_subscriber::registry().with(count.clone()), f);
    count.0.load(Ordering::Relaxed)
}

/// A frame with no room for the image reports no transmits, not the last
/// cutaway frame's.
#[test]
fn a_frame_without_room_reports_no_transmits() {
    let (mut r, _wire) = kitty(120, 40);
    r.render(&office(), t0()).expect("render");
    let cutaway = |r: &TuiRenderer<Window>| r.cutaway.as_ref().expect("a cutaway").last_send();
    assert_ne!(cutaway(&r).sent, 0, "the first frame sent its tiles");
    let (cols, rows) = too_small_terminal();
    r.terminal.backend_mut().resize(cols, rows);
    r.render(&office(), t0()).expect("render");
    assert_ne!(cutaway(&r).dirty, crate::jank::Painted::All);
    assert_eq!(cutaway(&r).sent, 0);
}

/// A whole send for a view the terminal had not shown says so, though the
/// scene repainted nothing: a first frame, a floor, each slide frame.
#[test]
fn a_new_view_is_reported_fresh() {
    let (cols, rows) = crate::tui::renderer::min_terminal_size();
    let (mut r, _wire) = kitty(cols, rows);
    let fresh = |r: &TuiRenderer<Window>| r.cutaway.as_ref().expect("a cutaway").last_send().fresh;
    let scene = two_floor_scene();
    let now = t0();
    r.render(&scene, now).expect("render");
    assert!(fresh(&r), "the first frame");
    r.render(&scene, now).expect("render");
    assert!(!fresh(&r), "the same floor again");
    r.navigate_floor(1, now);
    r.render(&scene, now + Duration::from_millis(1))
        .expect("render");
    assert!(r.transition().is_some() && fresh(&r), "a slide frame");
}

/// A frame the flash hold keeps back reports no transmits, not the last
/// frame's, on a floor and sliding.
#[test]
fn a_held_frame_reports_no_transmits() {
    use crate::test_flash::{held_frames, storm_strike};
    let strike = storm_strike();
    let [dark, late, held, _] = held_frames(&strike);
    let (cols, rows) = crate::tui::renderer::min_terminal_size();
    let cutaway = |r: &TuiRenderer<Window>| r.cutaway.as_ref().expect("a cutaway").last_send();
    for slide in [false, true] {
        let (mut r, _wire, screen) = on_screen(cols, rows, ImageProtocol::Kitty);
        r.set_weather(strike.weather);
        r.set_motion(pixtuoid_scene::anim::Motion::Full);
        let scene = two_floor_scene();
        if slide {
            r.navigate_floor(1, dark);
        }
        for at in [dark, late] {
            render_at(&mut r, &screen, &scene, at);
        }
        assert_ne!(cutaway(&r).sent, 0, "the late phase sent, slide {slide}");
        render_at(&mut r, &screen, &scene, held);
        assert_eq!(
            cutaway(&r),
            crate::jank::FrameSend::default(),
            "slide {slide}"
        );
        assert_eq!(r.transition().is_some(), slide);
    }
}

/// Text and image never share a cell: placeholders fill the scene but the
/// world's text, and never the footer row.
#[test]
fn placeholders_fill_the_scene_and_never_the_footer() {
    let (cols, rows) = (120, 40);
    let (mut r, _wire) = kitty(cols, rows);
    r.render(&office(), t0()).expect("render");
    let text = text_cells(&world_text(&r));
    assert!(
        !text.is_empty(),
        "premise: the office has a board and a badge"
    );
    let buf = r.frame_buffer();
    for p in crate::tui::renderer::scene_rect(buf.area).positions() {
        let placeholder = buf[p].symbol().starts_with(PLACEHOLDER);
        assert_eq!(placeholder, !text.contains(&(p.x, p.y)), "{p:?}");
    }
    assert_eq!(placeholders_in_row(&r, rows - 1), 0);
}

/// The board's star is a link in both looks: the pointer finds it on the
/// cells each writes it in, which are the same.
#[test]
fn the_star_is_clickable_in_both_looks() {
    use crate::tui::hit_test::SceneHit;
    let (mut cutaway, _wire) = kitty(120, 40);
    cutaway.render(&office(), t0()).expect("render");
    let mut classic = build(120, 40, vec![]);
    classic.render(&office(), t0()).expect("render");
    let star_cells = |r: &dyn Fn(u16, u16) -> bool| {
        (0..40u16)
            .flat_map(|row| (0..120u16).map(move |col| (col, row)))
            .filter(|&(col, row)| r(col, row))
            .collect::<Vec<_>>()
    };
    let on_classic = star_cells(&|c, r| matches!(classic.scene_hit_at(c, r), Some(SceneHit::Star)));
    let on_cutaway = star_cells(&|c, r| matches!(cutaway.scene_hit_at(c, r), Some(SceneHit::Star)));
    let buf = classic.terminal.backend().buffer();
    let star: Vec<char> = "\u{2605} Star".chars().collect();
    let width = star.len() as u16;
    let written: Vec<(u16, u16)> = (0..40u16)
        .flat_map(|row| (0..=120 - width).map(move |col| (col, row)))
        .find(|&(col, row)| {
            (col..)
                .zip(&star)
                .all(|(x, c)| buf[(x, row)].symbol() == &*c.encode_utf8(&mut [0; 4]))
        })
        .map(|(col, row)| (col..col + width).map(|x| (x, row)).collect())
        .expect("the classic writes the star");
    assert_eq!(
        on_classic, written,
        "the classic's star is a link on its cells"
    );
    assert_eq!(
        on_cutaway, on_classic,
        "the cutaway's star is the same link"
    );
}

/// World text brings its own fill: no image lies under it, so a cell left on
/// the terminal's own background is a hole in the office. The board's is the
/// sign's, as the half-blocks beside its lines show it.
#[test]
fn no_world_text_sits_on_the_terminals_own_background() {
    use ratatui::style::Color;
    for protocol in [
        ImageProtocol::Kitty,
        ImageProtocol::Sixel,
        ImageProtocol::Iterm2,
    ] {
        let (mut r, _wire) = painter(120, 40, protocol);
        r.render(&office(), t0()).expect("render");
        let text = text_cells(&world_text(&r));
        assert!(
            !text.is_empty(),
            "premise: the office has a board and a badge"
        );
        let buf = r.frame_buffer();
        let bare: Vec<_> = (text.into_iter())
            .filter(|&at| buf[at].bg == Color::Reset)
            .collect();
        assert!(bare.is_empty(), "{protocol:?}: {bare:?}");
    }
    let mut r = build(120, 40, vec![]);
    r.render(&office(), t0()).expect("render");
    let board = r.session.picture().and_then(|picture| match picture {
        pixtuoid_scene::look::Picture::Floor(floor) => Some(floor.hits.layout().board()),
        _ => None,
    });
    let board = board.expect("a floor is drawn");
    let buf = r.frame_buffer();
    let bottom = board.y + board.height;
    for row in board.y / 2..bottom / 2 {
        let fills: std::collections::HashSet<_> = (board.x..board.x + board.width)
            .map(|x| buf[(x, row)].bg)
            .collect();
        assert_eq!(fills.len(), 1, "row {row} of the sign: {fills:?}");
    }
}

/// On every cell the sign's text keeps between the sides of its frame, where
/// each cell of text is a hole in the image, fills the rows from its first
/// one on, and says who needs you.
#[test]
fn the_signs_text_keeps_inside_its_frame_on_every_cell() {
    const UP: Duration = Duration::from_secs(83 * 60);
    let mut asking = idle("/k/0.jsonl", 0, t0() - UP);
    asking.state = ActivityState::RequiresAction { reason: None };
    let upstairs = slot(AgentId::from_transcript_path("/k/1.jsonl"), 1, 0, t0());
    let mut scene = scene_with(vec![asking, upstairs], 16);
    scene.today = Some(pixtuoid_core::state::Today::new(
        jiff::civil::date(2027, 1, 15),
        1_200_000,
        38,
    ));
    for (w, h, lines) in [
        // iTerm2's default font, then WezTerm's, at 2x: narrower than a unit,
        // so a line's first cell can start on the frame, and three places a
        // row apart in the office skip one here.
        (14, 28, 3),
        (14, 34, 3),
        (15, 32, 3),
        (7, 14, 3),
        (10, 20, 3),
        // kitty's defaults, at 2x and on Linux at 1x: wider than a unit, so
        // the sign holds fewer cells than it is units wide.
        (14, 25, 3),
        (9, 18, 3),
        (17, 37, 3),
        // Tall enough that two of the three places share a row.
        (17, 40, 2),
        (17, 41, 2),
        (9, 20, 2),
        (9, 23, 2),
    ] {
        let (mut r, _wire) = kitty(130, 44);
        r.render(&scene, t0()).expect("render");
        r.terminal.backend_mut().zoom(CellSize { w, h });
        r.render(&scene, t0()).expect("render");
        let map = r.screen.shown().expect("a frame drawn").geometry().map();
        assert_eq!((map.cell.w, map.cell.h), (w, h), "premise: refit");
        let Some(pixtuoid_scene::look::Picture::Floor(floor)) = r.session.picture() else {
            panic!("premise: a floor is drawn");
        };
        let board = floor.hits.layout().board();
        let (west, east) = (board.x * map.scale, (board.x + board.width) * map.scale);
        let south = (board.y + board.height + 1) * map.scale;
        // The sign's cells and as much of the wall again, for a line that
        // runs on past the frame.
        let buf = world_text(&r);
        let sign: Vec<(u16, u16)> = (text_cells(&buf).into_iter())
            .filter(|&(x, y)| x * w < 2 * east && y * h < south)
            .collect();
        let over: Vec<_> = (sign.iter())
            .filter(|&&(x, _)| x * w < west || (x + 1) * w > east)
            .collect();
        assert!(over.is_empty(), "{w}x{h}: text on the frame at {over:?}");
        let written: Vec<(u16, String)> = (0..south.div_ceil(h))
            .map(|y| (0..east / w).map(|x| buf[(x, y)].symbol()).collect())
            .enumerate()
            .filter(|(_, line): &(usize, String)| !line.trim().is_empty())
            .map(|(y, line)| (y as u16, line.trim().to_owned()))
            .collect();
        let first = written.first().expect("premise: a sign").0;
        let rows: Vec<u16> = written.iter().map(|&(y, _)| y).collect();
        assert_eq!(rows, (first..first + lines).collect::<Vec<_>>(), "{w}x{h}");
        for ((_, line), words) in
            written
                .iter()
                .zip(["pixtuoid", "\u{25b2}1 req", "up 1h23m  F1/2"])
        {
            assert!(line.starts_with(words), "{w}x{h}: {line:?}");
        }
    }
}

/// A refused frame sends no tiles and leaves no hit targets behind.
#[test]
fn shrinking_under_the_minimum_refuses_the_cutaway_frame() {
    let (cols, rows) = (120, 40);
    let (mut r, wire) = kitty(cols, rows);
    let scene = office();
    r.render(&scene, t0()).expect("render");
    assert!(r.scene_area_at(cols / 2, rows / 2).is_some());
    wire.take();
    let (small_cols, small_rows) = too_small_terminal();
    r.terminal.backend_mut().resize(small_cols, small_rows);
    r.render(&scene, t0()).expect("render");
    assert!(!wire.take().contains(TRANSMIT));
    assert_eq!(r.scene_area_at(cols / 2, rows / 2), None);
    assert!(r.drawn_pet().is_none());
}

/// A resize clears the screen ratatui redraws, SIXEL and iTerm2 pixels with
/// it: a terminal shrunk under the minimum and restored gets every tile again.
/// Both refusal arms: the layout's, and the scene minimum's.
#[test]
fn a_terminal_restored_from_too_small_gets_every_tile_again() {
    use crate::tui::renderer::{FOOTER_ROWS, MIN_SCENE_HEIGHT, min_terminal_size};
    let (cols, rows) = min_terminal_size();
    let smalls = [
        too_small_terminal(),
        (cols, MIN_SCENE_HEIGHT + FOOTER_ROWS - 1),
    ];
    for (protocol, intro) in [
        (ImageProtocol::Sixel, SIXEL),
        (ImageProtocol::Iterm2, ITERM2),
    ] {
        let scene = office();
        let cadence = protocol.cadence();
        // The images the last of three frames sends.
        let sent = |between: (u16, u16)| {
            let (mut r, wire, screen) = on_screen(cols, rows, protocol);
            render_at(&mut r, &screen, &scene, t0());
            wire.take();
            r.terminal.backend_mut().resize(between.0, between.1);
            render_at(&mut r, &screen, &scene, t0() + cadence);
            r.terminal.backend_mut().resize(cols, rows);
            render_at(&mut r, &screen, &scene, t0() + cadence * 2);
            wire.take().matches(intro).count()
        };
        // Every tile, as a fresh terminal gets that last frame: the text it
        // carves moves with the board's flap.
        let all = {
            let (mut r, wire) = painter(cols, rows, protocol);
            r.render(&scene, t0() + cadence * 2).expect("render");
            wire.take().matches(intro).count()
        };
        let steady = sent((cols, rows));
        assert!(
            steady < all,
            "{protocol:?}: {steady} of {all} change anyway"
        );
        for (small_cols, small_rows) in smalls {
            assert_eq!(
                sent((small_cols, small_rows)),
                all,
                "{protocol:?} from {small_cols}x{small_rows}"
            );
        }
    }
}

/// A whole SIXEL tile, no text carved out of it, for a `cell`-sized cell.
fn whole_tile(cell: CellSize) -> String {
    let shape = ImageProtocol::Sixel.tile();
    format!(
        "{SIXEL}\"1;1;{};{}",
        shape.cols * cell.w,
        shape.rows * cell.h
    )
}

/// The plan's cell may differ from the window's from the start, as inside tmux:
/// `doctor`, the boot seed and the painted office all read the plan's until a
/// font zoom moves the window's.
#[test]
fn the_plans_cell_holds_until_the_windows_moves() {
    let (cols, rows) = crate::tui::renderer::min_terminal_size();
    let padded = CellSize {
        w: CELL.w + 1,
        h: CELL.h + 2,
    };
    let (mut r, wire, screen) = on_screen(cols, rows, ImageProtocol::Sixel);
    r.terminal.backend_mut().zoom(padded);
    let scene = office();
    let cadence = ImageProtocol::Sixel.cadence();
    render_at(&mut r, &screen, &scene, t0());
    assert!(wire.take().contains(&whole_tile(CELL)), "the plan's cell");
    let route = crate::graphics::Route::direct(ImageProtocol::Sixel, false);
    let office = plan(cols, rows, route).office_extent(ratatui::layout::Size::new(cols, rows));
    assert_eq!(
        r.office_extent(),
        (office.w, office.h),
        "the boot seed's office"
    );

    let zoomed = CellSize {
        w: CELL.w * 2,
        h: CELL.h * 2,
    };
    r.terminal.backend_mut().zoom(zoomed);
    render_at(&mut r, &screen, &scene, t0() + cadence);
    assert!(wire.take().contains(&whole_tile(zoomed)), "zoomed in");
    r.terminal.backend_mut().zoom(padded);
    render_at(&mut r, &screen, &scene, t0() + cadence * 2);
    assert!(wire.take().contains(&whole_tile(CELL)), "zoomed back");
}

/// Where the probe's window had no pixels, a run that starts in the classic
/// reads the window's cell with its first frame, as one starting in the cutaway
/// does, though it has room for the footer alone: a font zoom before the first
/// switch refits it to the zoomed cell.
#[test]
fn a_zoom_before_the_first_switch_to_the_cutaway_is_still_a_zoom() {
    let (cols, rows) = crate::tui::renderer::min_terminal_size();
    let (mut r, wire) = painter(cols, rows, ImageProtocol::Sixel);
    r.set_look(LookKind::Classic).expect("start in the classic");
    let scene = office();
    let cadence = ImageProtocol::Sixel.cadence();
    r.terminal.backend_mut().resize(cols, 1);
    r.render(&scene, t0()).expect("render");
    assert!(r.cached_layout().is_none(), "no floor is laid out");
    let zoomed = CellSize {
        w: CELL.w * 2,
        h: CELL.h * 2,
    };
    r.terminal.backend_mut().zoom(zoomed);
    r.terminal.backend_mut().resize(cols, rows);
    r.render(&scene, t0() + cadence).expect("render");
    wire.take();
    r.set_look(LookKind::Cutaway).expect("switch");
    r.render(&scene, t0() + cadence * 2).expect("render");
    assert!(wire.take().contains(&whole_tile(zoomed)), "the zoomed cell");
}

/// A window that reports 0 px on the first frame has read nothing, so the
/// plan's cell holds when the real cell arrives: it is no font zoom.
#[test]
fn a_first_frame_with_no_pixels_does_not_pose_as_the_windows_baseline() {
    let (cols, rows) = crate::tui::renderer::min_terminal_size();
    let padded = CellSize {
        w: CELL.w + 1,
        h: CELL.h + 2,
    };
    let (mut r, wire, screen) = on_screen(cols, rows, ImageProtocol::Sixel);
    r.terminal.backend_mut().zoom(CellSize { w: 0, h: 0 });
    let scene = office();
    render_at(&mut r, &screen, &scene, t0());
    assert!(wire.take().contains(&whole_tile(CELL)), "the plan's cell");
    r.terminal.backend_mut().zoom(padded);
    render_at(
        &mut r,
        &screen,
        &scene,
        t0() + ImageProtocol::Sixel.cadence(),
    );
    assert_eq!(wire.take(), "", "the plan's cell holds, nothing re-cut");
    let route = crate::graphics::Route::direct(ImageProtocol::Sixel, false);
    let office = plan(cols, rows, route).office_extent(ratatui::layout::Size::new(cols, rows));
    assert_eq!(
        r.office_extent(),
        (office.w, office.h),
        "the boot seed's office"
    );
}

/// A font zoom changes the cell's pixels: the window's cell cuts the tiles,
/// classic paints while the cell is too small for the art, and the cutaway
/// returns once it fits.
#[test]
fn a_font_zoom_refits_the_cutaway_to_the_windows_cell() {
    let (cols, rows) = crate::tui::renderer::min_terminal_size();
    let (mut r, wire, screen) = on_screen(cols, rows, ImageProtocol::Sixel);
    let scene = office();
    let cadence = ImageProtocol::Sixel.cadence();
    render_at(&mut r, &screen, &scene, t0());
    assert!(wire.take().contains(&whole_tile(CELL)));

    let zoomed = CellSize {
        w: CELL.w * 2,
        h: CELL.h * 2,
    };
    r.terminal.backend_mut().zoom(zoomed);
    render_at(&mut r, &screen, &scene, t0() + cadence);
    assert!(wire.take().contains(&whole_tile(zoomed)), "zoomed in");

    let tiny = CellSize {
        w: CELL.w / 2,
        h: CELL.h / 2,
    };
    let area = crate::tui::renderer::scene_rect(Rect::new(0, 0, cols, rows)).as_size();
    assert!(cutaway_fit(tiny, area, pack_arc().max_density_variant()).is_none());
    r.terminal.backend_mut().zoom(tiny);
    render_at(&mut r, &screen, &scene, t0() + cadence * 2);
    assert!(!wire.take().contains(SIXEL), "too small for the art");
    assert!(
        frame_text(r.frame_buffer()).contains('\u{2580}'),
        "classic paints meanwhile"
    );

    r.terminal.backend_mut().zoom(zoomed);
    render_at(&mut r, &screen, &scene, t0() + cadence * 3);
    assert!(wire.take().contains(&whole_tile(zoomed)), "zoomed back in");
}

/// While classic paints in the cutaway's place, a click hit-tests classic's
/// frame, never the canvas's last: an agent gone since is gone.
#[test]
fn a_cell_too_small_hit_tests_the_classic_frame() {
    let (cols, rows) = crate::tui::renderer::min_terminal_size();
    let (mut r, _wire) = kitty(cols, rows);
    let id = AgentId::from_transcript_path("/k/0.jsonl");
    r.render(&office(), t0()).expect("render");
    hover_agent(&mut r, id);
    let (col, row) = r.mouse_pos.expect("hovered");
    r.set_mouse_pos(None);
    r.terminal.backend_mut().zoom(CellSize {
        w: CELL.w / 2,
        h: CELL.h / 2,
    });
    r.render(&scene_with(vec![], 16), t0()).expect("render");
    assert_eq!(r.hit_test_agent_at(col, row), None);
}

/// A slide the terminal shrinks under mid-way is cancelled, as classic's is:
/// it lands on the destination floor, with nothing left to hit-test.
#[test]
fn shrinking_mid_slide_lands_on_the_destination() {
    let (cols, rows) = (120, 40);
    let (mut r, _wire) = kitty(cols, rows);
    let scene = two_floor_scene();
    r.render(&scene, t0()).expect("render");
    r.navigate_floor(1, t0());
    let (small_cols, small_rows) = too_small_terminal();
    r.terminal.backend_mut().resize(small_cols, small_rows);
    r.render(&scene, t0() + Duration::from_millis(100))
        .expect("render");
    assert!(r.transition().is_none());
    assert_eq!(r.current_floor(), 1);
    assert!(r.cached_layout().is_none());
    assert_eq!(r.scene_area_at(small_cols / 2, small_rows / 2), None);
}

/// A floor key pressed where the cutaway fits but the office can't lay out
/// lands its slide at once: the notice shows, not a slide of the floors drawn
/// before the terminal shrank.
#[test]
fn a_slide_the_office_cannot_lay_out_lands_at_once() {
    let (mut r, _wire) = kitty(120, 40);
    let scene = two_floor_scene();
    let mut now = t0();
    r.render(&scene, now).expect("render");
    // Both floors drawn, so each keeps a canvas a slide could compose.
    for floor in [1, 0] {
        r.navigate_floor(floor, now);
        render_until_settled(&mut r, &scene, &mut now, floor);
    }
    let (cols, rows) = too_small_terminal();
    r.terminal.backend_mut().resize(cols, rows);
    r.render(&scene, now).expect("render");
    assert_eq!(
        r.drawn_look(),
        LookKind::Cutaway,
        "premise: the cutaway fits, and the office refuses"
    );
    r.navigate_floor(1, now);
    r.render(&scene, now + PAINT_FRAME).expect("render");
    assert_eq!((r.transition().is_none(), r.current_floor()), (true, 1));
    assert!(frame_text(r.frame_buffer()).contains("too small"));
}

#[test]
fn a_modal_over_the_image_shows_its_text() {
    let (mut r, _wire) = kitty(120, 40);
    r.set_frames(
        RenderFrames {
            help_open: true,
            ..Default::default()
        },
        t0(),
    );
    r.render(&office(), t0()).expect("render");
    assert!(frame_text(r.frame_buffer()).contains("? Keyboard"));
}

/// A modal's drop shadow over kitty's placeholders leaves each naming the
/// image it named without the modal: its foreground colour is the image id.
#[test]
fn a_modal_shadow_leaves_kitty_placeholders_naming_their_images() {
    let (mut r, _wire) = kitty(120, 40);
    let scene = office();
    r.render(&scene, t0()).expect("render");
    let bare = r.frame_buffer().clone();
    r.set_frames(
        RenderFrames {
            help_open: true,
            ..Default::default()
        },
        t0(),
    );
    r.render(&scene, t0()).expect("render");
    let modal = r.frame_buffer();
    assert!(frame_text(modal).contains("? Keyboard"));
    let renamed: Vec<_> = modal
        .area
        .positions()
        .filter(|&p| modal[p].symbol().starts_with(PLACEHOLDER) && modal[p].fg != bare[p].fg)
        .collect();
    assert!(renamed.is_empty(), "placeholders renamed: {renamed:?}");
}

#[test]
fn a_redraw_re_sends_every_tile() {
    let (mut r, wire) = kitty(120, 40);
    let scene = office();
    r.render(&scene, t0()).expect("render");
    let tiles = wire.take().matches(TRANSMIT).count();
    r.redraw().expect("redraw");
    r.render(&scene, t0()).expect("render");
    assert_eq!(wire.take().matches(TRANSMIT).count(), tiles);
}

#[test]
fn an_agent_under_the_cutaway_is_hit_tested_on_the_canvas() {
    let (mut r, _wire) = kitty(120, 40);
    let scene = scene_with(vec![running("/k/0.jsonl", 0, "Bash", t0())], 16);
    r.render(&scene, t0()).expect("render");
    assert!(!frame_text(r.frame_buffer()).contains("Running"));
    hover_agent(&mut r, AgentId::from_transcript_path("/k/0.jsonl"));
    r.render(&scene, t0()).expect("render");
    assert!(
        frame_text(r.frame_buffer()).contains("Running"),
        "the hovered agent's tooltip"
    );
}

/// The pet and the gateways answer the pointer under the cutaway too: what
/// its tooltip names is what a click acts on, a hovered agent's tooltip
/// carrying the name the image's badge shows.
#[test]
fn what_the_tooltip_names_is_what_a_click_acts_on_under_the_cutaway() {
    let (mut r, _wire, _) = armed(140, 48, ImageProtocol::Kitty, vec![PetKind::Cat]);
    super::hit_test::the_tooltip_names_what_a_click_acts_on(&mut r, |a| a.label.to_string());
}

/// A click on an agent focuses it and a click on the pet pets it under the
/// cutaway too, through the mouse handler itself.
#[test]
fn a_click_focuses_an_agent_and_pets_the_pet_under_the_cutaway() {
    let (mut r, _wire, _) = armed(140, 48, ImageProtocol::Kitty, vec![PetKind::Cat]);
    super::hit_test::a_click_acts_on_what_it_hits(&mut r);
}

#[test]
fn sixel_and_iterm2_draw_changed_tiles_and_nothing_on_an_identical_frame() {
    for (protocol, intro) in [
        (ImageProtocol::Sixel, SIXEL),
        (ImageProtocol::Iterm2, ITERM2),
    ] {
        let (mut r, wire, screen) = on_screen(120, 40, protocol);
        let scene = office();
        r.render(&scene, t0()).expect("render");
        assert!(wire.take().contains(intro), "{protocol:?}");
        screen.advance(protocol.cadence());
        r.render(&scene, t0()).expect("render");
        assert_eq!(wire.take(), "", "{protocol:?}");
    }
}

/// Ratatui writes the scene's text and none of the image's cells.
#[test]
fn the_image_cells_are_never_written_by_ratatui() {
    let (cols, rows) = (120, 40);
    let (mut r, _wire) = painter(cols, rows, ImageProtocol::Sixel);
    r.render(&office(), t0()).expect("render");
    let world = world_text(&r);
    assert!(!text_cells(&world).is_empty(), "premise: there is text");
    assert_eq!(text_cells(r.frame_buffer()), text_cells(&world));
    let text = frame_text(r.frame_buffer());
    let lines: Vec<&str> = text.lines().collect();
    assert_ne!(
        lines[usize::from(rows - 1)].trim(),
        "",
        "the footer is text"
    );
}

#[test]
fn the_protocols_cadence_gates_its_transmits() {
    let (mut r, wire, screen) = on_screen(120, 40, ImageProtocol::Sixel);
    let scene = office();
    render_at(&mut r, &screen, &scene, t0());
    wire.take();
    r.forget_frame();
    let cadence = ImageProtocol::Sixel.cadence();
    render_at(&mut r, &screen, &scene, t0() + cadence / 2);
    assert_eq!(wire.take(), "", "inside the cadence, the tiles stay owed");
    render_at(&mut r, &screen, &scene, t0() + cadence);
    assert!(wire.take().contains(SIXEL));
}

/// A tile iTerm2 has held for a round of its picture numbers would show
/// another's, so before one is over every tile is sent again, changed or not,
/// once; kitty's images keep the ids we give them.
#[test]
fn every_tile_is_sent_again_before_iterm2s_picture_numbers_come_round() {
    for (protocol, intro, again) in [
        (ImageProtocol::Sixel, SIXEL, true),
        (ImageProtocol::Iterm2, ITERM2, true),
        (ImageProtocol::Kitty, TRANSMIT, false),
    ] {
        let (cols, rows) = crate::tui::renderer::min_terminal_size();
        let (mut r, wire, screen) = on_screen(cols, rows, protocol);
        let scene = office();
        let sent = |r: &mut TuiRenderer<Window>| {
            screen.advance(protocol.cadence());
            r.render(&scene, t0()).expect("render");
            wire.take().matches(intro).count()
        };
        let every = sent(&mut r);
        assert!(every > 1, "{protocol:?}");
        r.cutaway
            .as_mut()
            .expect("a cutaway")
            .having_sent(crate::tui::cutaway::PICTURES_BEFORE_WHOLE - 1);
        r.forget_frame();
        let sends = [sent(&mut r), sent(&mut r), sent(&mut r)];
        let owed = if again { every } else { 0 };
        assert_eq!(sends, [every, owed, 0], "{protocol:?}");
    }
}

/// The scene's cells last written with text the world does not set there now,
/// such as a tooltip's or a panel's, open or gone: ratatui skips an image cell,
/// so its backend keeps there what a terminal would.
fn overlay_text(r: &TuiRenderer<Window>) -> std::collections::BTreeSet<(u16, u16)> {
    &text_cells(r.frame_buffer()) - &text_cells(&world_text(r))
}

/// A tooltip shown between two sends has its tiles sent again at the next one,
/// around whatever of it is still there: gone, its cells are the image's, and
/// there, a terminal may have dropped the image it was written over.
#[test]
fn text_shown_between_two_sends_has_its_tiles_sent_again() {
    for stays in [false, true] {
        let (mut r, wire, screen) = on_screen(120, 40, ImageProtocol::Sixel);
        r.set_motion(pixtuoid_scene::anim::Motion::Still);
        let seated = t0() - Duration::from_secs(120);
        let scene = scene_with(vec![idle("/k/0.jsonl", 0, seated)], 16);
        let cadence = ImageProtocol::Sixel.cadence();
        render_at(&mut r, &screen, &scene, t0());
        let image = sixel_cells(&wire.take());
        hover_agent(&mut r, AgentId::from_transcript_path("/k/0.jsonl"));
        render_at(&mut r, &screen, &scene, t0() + cadence / 3);
        let tooltip = overlay_text(&r);
        assert!(!tooltip.is_empty(), "premise: it shows");
        if !stays {
            r.set_mouse_pos(None);
        }
        render_at(&mut r, &screen, &scene, t0() + cadence * 2 / 3);
        assert_eq!(wire.take(), "", "premise: both inside the cadence");

        render_at(&mut r, &screen, &scene, t0() + cadence);
        let sent = sixel_cells(&wire.take());
        let shape = r.cutaway.as_ref().expect("a cutaway").tile_shape();
        let tile = |&(x, y): &(u16, u16)| (x / shape.cols, y / shape.rows);
        let touched: std::collections::BTreeSet<_> = tooltip.iter().map(tile).collect();
        let kept: Vec<_> = image
            .difference(&sent)
            .filter(|c| touched.contains(&tile(c)) && !(stays && tooltip.contains(c)))
            .collect();
        assert!(kept.is_empty(), "stays {stays}, not sent again: {kept:?}");
    }
}

/// A pause stops the frame's time, not the wait between sends: a panel closed
/// under it leaves its cells to the image.
#[test]
fn text_gone_under_a_pause_goes_back_to_the_image() {
    let (mut r, wire, screen) = on_screen(120, 40, ImageProtocol::Sixel);
    let scene = office();
    r.render(&scene, t0()).expect("render");
    for help_open in [true, false] {
        wire.take();
        screen.advance(ImageProtocol::Sixel.cadence());
        let frames = RenderFrames {
            help_open,
            ..Default::default()
        };
        r.set_frames(frames, t0());
        r.render(&scene, t0()).expect("render");
    }
    let stale = &overlay_text(&r) - &sixel_cells(&wire.take());
    assert!(stale.is_empty(), "the panel's cells kept: {stale:?}");
}

/// A cleared screen shows nothing to wait for: the frame after a redraw
/// sends every tile at once, inside the cadence.
#[test]
fn a_redraw_sends_at_once_inside_the_cadence() {
    let (mut r, wire, screen) = on_screen(120, 40, ImageProtocol::Sixel);
    let scene = office();
    render_at(&mut r, &screen, &scene, t0());
    let tiles = wire.take().matches(SIXEL).count();
    r.redraw().expect("redraw");
    render_at(
        &mut r,
        &screen,
        &scene,
        t0() + ImageProtocol::Sixel.cadence() / 2,
    );
    assert_eq!(wire.take().matches(SIXEL).count(), tiles);
}

/// How `protocol`'s transmit of one tile opens.
fn intro(protocol: ImageProtocol) -> &'static str {
    match protocol {
        ImageProtocol::Kitty => TRANSMIT,
        ImageProtocol::Sixel => SIXEL,
        ImageProtocol::Iterm2 => ITERM2,
    }
}

/// Each phase of a strike stays on screen at least the photosensitive floor
/// on every protocol, at its cadence, at each frame grid: from the send that
/// first shows it to the one that replaces it. A strike lifts the whole room,
/// so a send of most of the tiles is a change of phase.
#[test]
fn each_strike_phase_holds_the_floor_on_screen_at_every_protocols_cadence() {
    use crate::test_flash::{assert_each_phase_holds_the_floor, frame_grid, lead, storm_strike};
    let strike = storm_strike();
    for protocol in [
        ImageProtocol::Kitty,
        ImageProtocol::Sixel,
        ImageProtocol::Iterm2,
    ] {
        for (frame, offset) in frame_grid(PAINT_FRAME) {
            let (cols, rows) = crate::tui::renderer::min_terminal_size();
            let (mut r, wire, screen) = on_screen(cols, rows, protocol);
            r.set_weather(strike.weather);
            r.set_motion(pixtuoid_scene::anim::Motion::Full);
            let scene = office();
            let now = strike.start - lead(frame) + offset;
            render_at(&mut r, &screen, &scene, now);
            let tiles = wire.take().matches(intro(protocol)).count();
            let mut changed = Vec::new();
            for now in crate::test_flash::frames_after(now, frame, strike.end + lead(frame)) {
                render_at(&mut r, &screen, &scene, now);
                if 2 * wire.take().matches(intro(protocol)).count() > tiles {
                    changed.push(now);
                }
            }
            let at = format!("{protocol:?}, a frame each {frame:?} from +{offset:?}");
            assert_each_phase_holds_the_floor(&changed, strike.changes.len(), &at);
        }
    }
}

/// A sliding frame whose strike phase would replace one shown under the floor
/// sends nothing; the frame the floor later does.
#[test]
fn a_held_slide_frame_sends_nothing() {
    use crate::test_flash::{held_frames, storm_strike};
    let strike = storm_strike();
    let [dark, late, held, shown] = held_frames(&strike);
    let (cols, rows) = crate::tui::renderer::min_terminal_size();
    let (mut r, wire, screen) = on_screen(cols, rows, ImageProtocol::Kitty);
    r.set_weather(strike.weather);
    r.set_motion(pixtuoid_scene::anim::Motion::Full);
    let scene = two_floor_scene();
    r.navigate_floor(1, dark);
    for at in [dark, late] {
        render_at(&mut r, &screen, &scene, at);
    }
    wire.take();
    render_at(&mut r, &screen, &scene, held);
    assert_eq!(wire.take(), "", "held");
    render_at(&mut r, &screen, &scene, shown);
    assert!(wire.take().contains(TRANSMIT), "shown");
    assert!(r.transition().is_some(), "still sliding");
}

/// A held cutaway frame writes nothing, its text and chrome as well as its
/// tiles, and a pointer hits the frame the terminal shows: agents the held
/// frame no longer draws are still hit where their tiles show them.
#[test]
fn a_held_cutaway_frame_leaves_the_pointer_hitting_the_one_on_screen() {
    use crate::test_flash::{held_frames, storm_strike};
    let strike = storm_strike();
    let [dark, late, held, _] = held_frames(&strike);
    let (cols, rows) = (140, 60);
    let (mut r, wire, screen) = on_screen(cols, rows, ImageProtocol::Kitty);
    r.set_weather(strike.weather);
    r.set_motion(pixtuoid_scene::anim::Motion::Full);
    let scene = office();
    for at in [dark, late] {
        render_at(&mut r, &screen, &scene, at);
    }
    let (col, row, id) = (0..rows)
        .flat_map(|row| (0..cols).map(move |col| (col, row)))
        .find_map(|(col, row)| Some((col, row, r.hit_test_agent_at(col, row)?)))
        .expect("the cutaway shows an agent");
    wire.take();
    let before = r.frame_buffer().clone();
    screen.at(held);
    r.render(&scene_with(vec![], 16), held).expect("render");
    assert!(!wire.take().contains(TRANSMIT), "premise: held");
    assert_eq!(
        *r.frame_buffer(),
        before,
        "nothing drawn over the held tiles"
    );
    assert_eq!(r.hit_test_agent_at(col, row), Some(id));
}

/// The tiles and the half-blocks are one screen under one hold: a strike
/// phase the cutaway showed holds the floor across a font zoom that falls
/// back to the half-blocks, whose first frame shows the next phase. Under a
/// hold per look, that frame went out at once.
#[test]
fn a_phase_holds_the_floor_across_a_fall_back_to_the_half_blocks() {
    use crate::test_flash::{held_frames, storm_strike};
    let strike = storm_strike();
    let [dark, late, held, shown] = held_frames(&strike);
    let (mut r, _wire, screen) = on_screen(140, 60, ImageProtocol::Kitty);
    r.set_weather(strike.weather);
    r.set_motion(pixtuoid_scene::anim::Motion::Full);
    let scene = office();
    for at in [dark, late] {
        render_at(&mut r, &screen, &scene, at);
    }
    assert!(!r.offers_walkable_debug(), "premise: the cutaway shows");
    let before = r.frame_buffer().clone();
    r.terminal.backend_mut().zoom(CellSize {
        w: CELL.w / 2,
        h: CELL.h / 2,
    });
    render_at(&mut r, &screen, &scene, held);
    assert!(
        r.offers_walkable_debug(),
        "premise: the half-blocks drew it"
    );
    assert_eq!(*r.frame_buffer(), before, "held");
    render_at(&mut r, &screen, &scene, shown);
    assert_ne!(*r.frame_buffer(), before, "shown");
}

/// A terminal resized under a hold gets its frame at once, alone or sliding:
/// a screen of a new shape shows nothing to hold.
#[test]
fn a_resized_terminal_is_never_held() {
    use crate::test_flash::{held_frames, storm_strike};
    let strike = storm_strike();
    let [dark, late, held, _] = held_frames(&strike);
    for sliding in [false, true] {
        let (cols, rows) = crate::tui::renderer::min_terminal_size();
        let (mut r, wire, screen) = on_screen(cols, rows, ImageProtocol::Kitty);
        r.set_weather(strike.weather);
        r.set_motion(pixtuoid_scene::anim::Motion::Full);
        let scene = two_floor_scene();
        if sliding {
            r.navigate_floor(1, dark);
        }
        for at in [dark, late] {
            render_at(&mut r, &screen, &scene, at);
        }
        wire.take();
        r.terminal.backend_mut().inner.resize(cols + 8, rows + 4);
        render_at(&mut r, &screen, &scene, held);
        assert!(wire.take().contains(TRANSMIT), "sliding {sliding}: sent");
    }
}

/// A phase holds the floor from when its write lands, not from when its frame
/// began: after a slow write, the next phase waits for the floor to pass on
/// the screen clock, though its frame's own clock says it has.
#[test]
fn a_slow_writes_phase_holds_the_floor_from_when_it_lands() {
    use crate::test_flash::{SLOW, storm_strike};
    let floor = Duration::from_millis(pixtuoid_scene::anim::PHOTOSENSITIVE_PHASE_MIN_MS);
    let strike = storm_strike();
    let [first, second] = [strike.changes[0], strike.changes[1]];
    let (cols, rows) = crate::tui::renderer::min_terminal_size();
    let (mut r, wire, screen) = on_screen(cols, rows, ImageProtocol::Kitty);
    r.set_weather(strike.weather);
    r.set_motion(pixtuoid_scene::anim::Motion::Full);
    let scene = office();
    render_at(&mut r, &screen, &scene, first - 2 * floor);
    *wire.slow.lock().expect("lock") = Some(Latency {
        screen: screen.clone(),
        by: SLOW,
    });
    render_at(&mut r, &screen, &scene, first);
    let landed = screen.now();
    *wire.slow.lock().expect("lock") = None;
    wire.take();
    assert!(
        second.duration_since(first).expect("in order") >= floor,
        "the frame clock says the floor has passed"
    );
    render_at(&mut r, &screen, &scene, second);
    assert_eq!(
        wire.take(),
        "",
        "held until the slow write's phase shows the floor"
    );
    let shown = std::time::UNIX_EPOCH + landed + floor;
    render_at(&mut r, &screen, &scene, shown);
    assert!(wire.take().contains(TRANSMIT), "shown once it has");
}

/// A pause freezes the frame clock inside a hold; the screen clock runs on,
/// so the hold runs out and the paused frame, with a theme change, is sent.
#[test]
fn a_pause_inside_a_hold_never_wedges_the_repaint() {
    use crate::test_flash::{held_frames, storm_strike};
    let floor = Duration::from_millis(pixtuoid_scene::anim::PHOTOSENSITIVE_PHASE_MIN_MS);
    let strike = storm_strike();
    let [dark, late, paused, _] = held_frames(&strike);
    let (cols, rows) = crate::tui::renderer::min_terminal_size();
    let (mut r, wire, screen) = on_screen(cols, rows, ImageProtocol::Kitty);
    r.set_weather(strike.weather);
    r.set_motion(pixtuoid_scene::anim::Motion::Full);
    let scene = office();
    for at in [dark, late] {
        render_at(&mut r, &screen, &scene, at);
    }
    wire.take();
    render_at(&mut r, &screen, &scene, paused);
    assert_eq!(wire.take(), "", "held");
    r.set_theme(dark_theme());
    screen.at(late);
    screen.advance(floor);
    r.render(&scene, paused).expect("render");
    assert!(
        wire.take().contains(TRANSMIT),
        "the paused frame went out once the hold ran out"
    );
}

/// When a modal reaches every tile, a strike shows in the cells it leaves
/// free, and each phase there holds the floor too.
#[test]
fn each_strike_phase_holds_the_floor_in_the_cells_a_full_modal_leaves() {
    use crate::test_flash::{assert_each_phase_holds_the_floor, frame_grid, lead, storm_strike};
    let strike = storm_strike();
    for (frame, offset) in frame_grid(PAINT_FRAME) {
        let (cols, rows) = crate::tui::renderer::min_terminal_size();
        let (mut r, wire, screen) = on_screen(cols, rows, ImageProtocol::Sixel);
        r.set_weather(strike.weather);
        r.set_motion(pixtuoid_scene::anim::Motion::Full);
        r.set_frames(
            RenderFrames {
                help_open: true,
                ..Default::default()
            },
            t0(),
        );
        let scene = office();
        let now = strike.start - lead(frame) + offset;
        render_at(&mut r, &screen, &scene, now);
        let free = sixel_cells(&wire.take());
        assert!(!free.is_empty(), "the modal leaves cells free");
        let mut changed = Vec::new();
        for now in crate::test_flash::frames_after(now, frame, strike.end + lead(frame)) {
            render_at(&mut r, &screen, &scene, now);
            if 2 * sixel_cells(&wire.take()).len() > free.len() {
                changed.push(now);
            }
        }
        let at = format!("a frame each {frame:?} from +{offset:?}");
        assert_each_phase_holds_the_floor(&changed, strike.changes.len(), &at);
    }
}

/// A starved neon's every catch, and every dark between, stays on screen at
/// least the photosensitive floor on every protocol, at its cadence, at each
/// frame grid: from the send of the tube's tiles that shows it to the one
/// that replaces it.
#[test]
fn each_stutter_phase_holds_the_floor_on_screen_at_every_protocols_cadence() {
    use crate::test_flash::{
        assert_each_phase_holds_the_floor, frame_grid, lead, neon_tube, starved_stutter,
    };
    let stutter = starved_stutter();
    let scene = scene_with(vec![], 16);
    let (cols, rows) = crate::tui::renderer::min_terminal_size();
    let area = crate::tui::renderer::scene_rect(Rect::new(0, 0, cols, rows));
    let in_tube = neon_tube();
    for protocol in [
        ImageProtocol::Kitty,
        ImageProtocol::Sixel,
        ImageProtocol::Iterm2,
    ] {
        for (frame, offset) in frame_grid(PAINT_FRAME) {
            let (mut r, wire, screen) = on_screen(cols, rows, protocol);
            r.set_weather(stutter.weather);
            r.set_motion(pixtuoid_scene::anim::Motion::Full);
            for at in stutter.setup {
                render_at(&mut r, &screen, &scene, at);
            }
            let shape = r.cutaway.as_ref().expect("a cutaway").tile_shape();
            let across = u32::from(area.width.div_ceil(shape.cols));
            let tiles: std::collections::BTreeSet<(u16, u16)> = area
                .positions()
                .filter(|p| in_tube(p.x, 2 * p.y))
                .map(|p| (p.x / shape.cols, p.y / shape.rows))
                .collect();
            let tube_sent = |wire: &str| match protocol {
                ImageProtocol::Kitty => kitty_images(wire).iter().any(|&(id, _)| {
                    tiles.iter().any(|&(tx, ty)| {
                        id == crate::graphics::kitty::process_base()
                            + u32::from(ty) * across
                            + u32::from(tx)
                    })
                }),
                ImageProtocol::Sixel | ImageProtocol::Iterm2 => tiles.iter().any(|&(tx, ty)| {
                    let at = (ty * shape.rows + 1, tx * shape.cols + 1);
                    wire.contains(&format!("\x1b[{};{}H{}", at.0, at.1, intro(protocol)))
                }),
            };
            let now = stutter.start - lead(frame) + offset;
            render_at(&mut r, &screen, &scene, now);
            wire.take();
            let mut changed = Vec::new();
            for now in crate::test_flash::frames_after(now, frame, stutter.end + lead(frame)) {
                render_at(&mut r, &screen, &scene, now);
                if tube_sent(&wire.take()) {
                    changed.push(now);
                }
            }
            let at = format!("{protocol:?}, a frame each {frame:?} from +{offset:?}");
            assert_each_phase_holds_the_floor(&changed, stutter.changes.len(), &at);
        }
    }
}

/// Each kitty image the wire carried, in order: its id and its pixels,
/// inflated, or read from shared memory as a terminal reads it (`t=s`, `S`).
fn kitty_images(wire: &str) -> Vec<(u32, Vec<u8>)> {
    let mut images = Vec::new();
    let mut open: Option<(u32, Option<usize>, String)> = None;
    for escape in wire
        .split("\x1b\\")
        .filter_map(|e| e.split_once("\x1b_G").map(|(_, e)| e))
    {
        let (keys, payload) = escape.split_once(';').expect("a payload");
        if let Some(id) = keys.split(',').find_map(|k| k.strip_prefix("i=")) {
            let shared = keys
                .contains("t=s")
                .then(|| keys.split(',').find_map(|k| k.strip_prefix("S=")))
                .flatten()
                .map(|len| len.parse().expect("a length"));
            open = Some((id.parse().expect("an id"), shared, String::new()));
        }
        let (_, _, data) = open.as_mut().expect("an image under way");
        data.push_str(payload);
        if keys.contains("m=0") {
            let (id, shared, data) = open.take().expect("an image under way");
            let bytes = base64_simd::STANDARD
                .decode_to_vec(data.as_bytes())
                .expect("base64");
            let rgb = match shared {
                #[cfg(unix)]
                Some(len) => crate::graphics::shm::read_and_unlink(
                    std::str::from_utf8(&bytes).expect("a name"),
                    len,
                )
                .expect("the object holds the tile"),
                #[cfg(not(unix))]
                Some(_) => unreachable!("shared memory is Unix-only"),
                None => miniz_oxide::inflate::decompress_to_vec_zlib(&bytes).expect("zlib"),
            };
            images.push((id, rgb));
        }
    }
    images
}

/// Through shared memory the terminal receives every tile the escapes would
/// carry, pixel for pixel: the medium changes how, never what.
#[cfg(unix)]
#[test]
fn shared_memory_carries_the_tiles_the_escapes_would() {
    let run = |shm| {
        let (cols, rows) = (120, 40);
        let mut r = TuiRenderer::new(
            Terminal::new(Window::new(cols, rows)).expect("terminal"),
            normal_theme(),
            Vec::new(),
            pack_arc(),
        );
        let wire = Wire::default();
        let out = crate::tui::FrameOut::new(wire.clone(), false);
        r.present_through(out.clone());
        r.set_looks(
            enum_map::EnumMap::default(),
            Some(TileCutaway::new(
                plan(
                    cols,
                    rows,
                    crate::graphics::Route::of(ImageProtocol::Kitty, false, shm),
                ),
                Box::new(out),
            )),
            pixtuoid_scene::look::LookKind::Cutaway,
        );
        r.render(&office(), t0()).expect("render");
        kitty_images(&wire.take())
    };
    let direct = run(false);
    assert!(!direct.is_empty(), "the first frame sends its tiles");
    assert_eq!(run(true), direct);
}

/// A floor switch slides the cutaway the way classic slides its half-blocks:
/// mid-slide, the middle tile shows neither floor and nothing is
/// hit-tested; then it settles on the destination.
#[test]
fn a_floor_switch_slides_the_cutaway_then_settles() {
    let (mut r, wire) = kitty(120, 40);
    let scene = two_floor_scene();
    let mut now = t0();
    r.render(&scene, now).expect("render");
    let shape = r.cutaway.as_ref().expect("a cutaway").tile_shape();
    let across = 120u32.div_ceil(u32::from(shape.cols));
    let down = 40u32.div_ceil(u32::from(shape.rows));
    let middle = crate::graphics::kitty::process_base() + across * (down / 2) + across / 2;
    let tile = |sent: &str| {
        kitty_images(sent)
            .into_iter()
            .rev()
            .find(|(id, _)| *id == middle)
            .map(|(_, rgb)| rgb)
    };
    let before = tile(&wire.take()).expect("the first frame sends every tile");

    r.navigate_floor(1, now);
    let half = Duration::from_millis(r.transition().expect("sliding").duration_ms / 2);
    r.render(&scene, now + half).expect("render");
    // What the terminal shows for the tile: its last transmit, or the one
    // before when none came.
    let mid = tile(&wire.take()).unwrap_or_else(|| before.clone());
    assert!(r.transition().is_some());
    assert!(r.cached_layout().is_none());
    let area = r.frame_buffer().area;
    assert!(
        area.positions()
            .all(|p| r.hit_test_agent_at(p.x, p.y).is_none())
    );

    now += half;
    render_until_settled(&mut r, &scene, &mut now, 1);
    let after = tile(&wire.take()).unwrap_or_else(|| mid.clone());
    assert!(mid != before && mid != after);
    assert_eq!(r.current_floor(), 1);
    hover_agent(&mut r, AgentId::from_transcript_path("/n/1.jsonl"));
}

/// A slide is no resize: the extent a resize changes holds through it, so the
/// slide runs its course rather than landing after its first frame; a resize
/// lands it on the destination.
#[test]
fn a_cutaway_slide_runs_until_a_resize_lands_it() {
    let (cols, rows) = (120, 40);
    let (mut r, _wire) = kitty(cols, rows);
    let scene = two_floor_scene();
    let start = t0();
    r.render(&scene, start).expect("render");
    let extent = r.office_extent();
    r.navigate_floor(1, start);
    let slide = Duration::from_millis(r.transition().expect("sliding").duration_ms);
    let frames = 4;
    let at = |frame| start + slide * frame / frames;
    for frame in 1..frames - 1 {
        r.render(&scene, at(frame)).expect("render");
        assert_eq!(r.office_extent(), extent, "frame {frame}");
        assert!(r.transition().is_some(), "landed at frame {frame}");
    }
    r.terminal.backend_mut().resize(cols - 1, rows);
    r.render(&scene, at(frames - 1)).expect("render");
    assert!(r.transition().is_none());
    assert_eq!(r.current_floor(), 1);
}

/// A modal's tiles are sent but for its cells, and once it closes, the
/// cells it held go back to the image: all of them but the world's text.
#[test]
fn the_cells_a_modal_held_go_back_to_the_image_when_it_closes() {
    let (cols, rows) = (120, 40);
    let (mut r, wire, screen) = on_screen(cols, rows, ImageProtocol::Sixel);
    let scene = office();
    let cadence = ImageProtocol::Sixel.cadence();
    render_at(&mut r, &screen, &scene, t0());
    wire.take();
    let frames = RenderFrames {
        help_open: true,
        ..Default::default()
    };
    r.set_frames(frames, t0());
    render_at(&mut r, &screen, &scene, t0() + cadence);
    let held = text_cells(r.frame_buffer());
    let open = sixel_cells(&wire.take());
    assert!(!open.is_empty(), "the modal's tiles are sent");
    assert!(open.is_disjoint(&held), "never over its text");

    r.set_frames(RenderFrames::default(), t0());
    render_at(&mut r, &screen, &scene, t0() + cadence * 2);
    let lost = &overlay_text(&r) - &sixel_cells(&wire.take());
    assert!(lost.is_empty(), "left to the modal's text: {lost:?}");
}

#[test]
fn a_grid_image_arms_the_unwinds_erase() {
    let erases = |drew: &AtomicBool| {
        crate::graphics::grid_unwind(drew.load(Ordering::Relaxed))
            .windows(4)
            .any(|w| w == b"\x1b[2J")
    };
    let (mut r, _wire, in_grid) = armed(120, 40, ImageProtocol::Sixel, vec![]);
    assert!(!erases(in_grid), "nothing drawn yet");
    r.render(&office(), t0()).expect("render");
    assert!(erases(in_grid));
}

/// While a modal stays open, no image is drawn over its text, tick after
/// tick, though every tile is owed.
#[test]
fn no_image_is_drawn_over_text() {
    let (mut r, wire, screen) = on_screen(120, 40, ImageProtocol::Sixel);
    let scene = office();
    let cadence = ImageProtocol::Sixel.cadence();
    render_at(&mut r, &screen, &scene, t0());
    wire.take();
    r.set_frames(
        RenderFrames {
            help_open: true,
            ..Default::default()
        },
        t0(),
    );
    r.redraw().expect("redraw");
    // The backend keeps a cell's last text under an image ratatui skips, so
    // a frame's text is the modal's, as the cleared screen first got it, and
    // the world's of that frame.
    let mut modal = None;
    for tick in 1..4 {
        render_at(&mut r, &screen, &scene, t0() + cadence * tick);
        let sent = sixel_cells(&wire.take());
        let world = text_cells(&world_text(&r));
        let modal = modal.get_or_insert_with(|| {
            assert!(!sent.is_empty(), "the cells the modal leaves free are sent");
            overlay_text(&r)
        });
        assert!(sent.is_disjoint(modal), "tick {tick}: over the modal");
        assert!(
            sent.is_disjoint(&world),
            "tick {tick}: over the world's text"
        );
    }
}

/// Nor over the second cell of a wide character in an agent's badge.
#[test]
fn no_image_is_drawn_over_half_a_wide_character() {
    let (mut r, wire) = painter(120, 40, ImageProtocol::Sixel);
    let mut agent = idle("/k/0.jsonl", 0, t0() - Duration::from_secs(300));
    agent.label = "cc\u{b7}\u{65e5}".into();
    r.render(&scene_with(vec![agent], 16), t0())
        .expect("render");
    let buf = r.frame_buffer();
    let wide = buf
        .area
        .positions()
        .find(|&p| buf[p].symbol() == "\u{65e5}")
        .expect("the agent's badge");
    let sent = sixel_cells(&wire.take());
    assert!(!sent.is_empty(), "premise: the office is sent");
    assert!(!sent.contains(&(wide.x + 1, wide.y)), "at {wide:?}");
}

/// A backend that marks on its `tap` wire where each flush of cells lands
/// among the transmits.
type Logged = Tapped<Window, Wire>;

const FLUSH: &str = "<flush>";

impl Tap<Window> for Wire {
    fn on_draw(&mut self, cells: &[(u16, u16, &ratatui::buffer::Cell)]) {
        if !cells.is_empty() {
            self.bytes
                .lock()
                .expect("lock")
                .extend_from_slice(FLUSH.as_bytes());
        }
    }
}

/// kitty's images go out before the placeholders that show them; SIXEL's
/// after the cells they must avoid.
#[test]
fn kitty_transmits_before_the_flush_and_sixel_after() {
    for (protocol, intro, first) in [
        (ImageProtocol::Kitty, TRANSMIT, true),
        (ImageProtocol::Sixel, SIXEL, false),
    ] {
        let wire = Wire::default();
        let backend = Logged {
            inner: Window::new(120, 40),
            tap: wire.clone(),
        };
        let mut r = TuiRenderer::new(
            Terminal::new(backend).expect("terminal"),
            normal_theme(),
            vec![],
            pack_arc(),
        );
        r.set_looks(
            enum_map::EnumMap::default(),
            Some(
                TileCutaway::new(
                    plan(120, 40, crate::graphics::Route::direct(protocol, false)),
                    Box::new(wire.clone()),
                )
                .arming(Box::leak(Box::new(AtomicBool::new(false)))),
            ),
            pixtuoid_scene::look::LookKind::Cutaway,
        );
        r.render(&office(), t0()).expect("render");
        let sent = wire.take();
        let (image, flush) = (
            sent.find(intro).expect("an image"),
            sent.find(FLUSH).expect("a flush"),
        );
        assert_eq!(image < flush, first, "{protocol:?}");
    }
}

/// The cutaway's twin of the classic's refused-frame clamp: the door closes
/// on time while the frame is refused.
#[test]
fn a_refused_cutaway_frame_keeps_the_doors_clamp_on_time() {
    let (mut r, _wire) = kitty(120, 40);
    let scene = office();
    r.render(&scene, t0()).expect("render");
    assert!(
        r.session.floor(0).expect("a floor").ctx.door_anim_max_ms > 0,
        "the entry walk holds the door"
    );
    let (small_cols, small_rows) = too_small_terminal();
    r.terminal.backend_mut().resize(small_cols, small_rows);
    r.render(&scene, t0() + Duration::from_secs(600))
        .expect("render");
    assert_eq!(
        r.session.floor(0).expect("a floor").ctx.door_anim_max_ms,
        0,
        "the walk long arrived"
    );
}

/// A slide cancelled on its first frame never paints, so nothing marks the
/// screen as the slide's; the destination floor drawn before still repaints
/// whole once the terminal is back, not as a diff of its own last frame.
#[test]
fn a_slide_cancelled_on_its_first_frame_repaints_the_destination_whole() {
    let (cols, rows) = (120, 40);
    let (mut r, wire) = painter(cols, rows, ImageProtocol::Sixel);
    let scene = two_floor_scene();
    let mut now = t0();
    r.render(&scene, now).expect("render");
    let every = wire.take().matches(SIXEL).count();
    r.navigate_floor(1, now);
    render_until_settled(&mut r, &scene, &mut now, 1);
    r.navigate_floor(0, now);
    render_until_settled(&mut r, &scene, &mut now, 0);
    r.navigate_floor(1, now);
    let (small_cols, small_rows) = too_small_terminal();
    r.terminal.backend_mut().resize(small_cols, small_rows);
    now += ImageProtocol::Sixel.cadence();
    r.render(&scene, now).expect("render");
    assert_eq!(r.current_floor(), 1);
    r.terminal.backend_mut().resize(cols, rows);
    wire.take();
    now += ImageProtocol::Sixel.cadence();
    r.render(&scene, now).expect("render");
    assert_eq!(wire.take().matches(SIXEL).count(), every);
}

/// A floor can leave the screen without a slide: the top floor's last agent
/// ends, the floor count drops, and the view clamps to the floor below. That
/// floor's raster diffs against its own last frame, not the vanished floor
/// on screen, so the terminal ends up holding exactly what a fresh painter of
/// that floor sends.
#[test]
fn a_floor_clamped_into_view_repaints_whole() {
    let held = |wire: &str, tiles: &mut std::collections::BTreeMap<u32, Vec<u8>>| {
        tiles.extend(kitty_images(wire));
    };
    let (cols, rows) = (120, 40);
    let (mut r, wire) = kitty(cols, rows);
    let mut scene = two_floor_scene();
    let mut now = t0();
    let mut terminal = std::collections::BTreeMap::new();
    r.render(&scene, now).expect("render");
    r.navigate_floor(1, now);
    render_until_settled(&mut r, &scene, &mut now, 1);
    scene
        .agents
        .remove(&AgentId::from_transcript_path("/n/1.jsonl"));
    now += ImageProtocol::Kitty.cadence();
    r.render(&scene, now).expect("render");
    assert_eq!(r.current_floor(), 0, "the view clamped");
    held(&wire.take(), &mut terminal);

    let (mut fresh, fresh_wire) = kitty(cols, rows);
    fresh.render(&scene, now).expect("render");
    let mut want = std::collections::BTreeMap::new();
    held(&fresh_wire.take(), &mut want);
    assert!(
        terminal == want,
        "the terminal still shows the vanished floor"
    );
}

/// [`keys::WALKABLE`](crate::panels::keys::WALKABLE) follows the look the last
/// frame drew: not listed or read under the cutaway, which never draws the
/// walkable layer, and listed, read and drawn while a cell too small for the
/// art falls back to the half-blocks.
#[cfg(debug_assertions)]
#[test]
fn w_follows_the_look_the_frame_drew() {
    use crossterm::event::KeyCode;
    let (mut r, _wire) = kitty(140, 60);
    let scene = office();
    let cadence = ImageProtocol::Kitty.cadence();
    let w = |r: &mut TuiRenderer<Window>| {
        crate::tui::toggle_walkable_debug(
            r,
            KeyCode::Char('w'),
            &crate::panels::ModalState::closed(),
        )
    };
    // The help the frame draws: its text, read off the composed cells.
    let help = |r: &mut TuiRenderer<Window>, at| {
        r.set_frames(
            RenderFrames {
                help_open: true,
                ..Default::default()
            },
            t0(),
        );
        r.render(&scene, at).expect("render");
        let text = frame_text(r.frame_buffer());
        r.set_frames(RenderFrames::default(), t0());
        text
    };
    r.render(&scene, t0()).expect("render");
    assert!(!r.offers_walkable_debug(), "the cutaway");
    let text = help(&mut r, t0() + cadence);
    assert!(text.contains("Keyboard"), "premise: the help is drawn");
    assert!(!text.contains("walkable"), "the cutaway's help: {text}");
    assert!(!w(&mut r) && !r.debug_walkable());

    r.terminal.backend_mut().zoom(CellSize {
        w: CELL.w / 2,
        h: CELL.h / 2,
    });
    r.render(&scene, t0() + cadence * 2).expect("render");
    assert!(r.offers_walkable_debug(), "the fallback");
    let text = help(&mut r, t0() + cadence * 3);
    assert!(text.contains("walkable"), "the fallback's help: {text}");
    r.render(&scene, t0() + cadence * 4).expect("render");
    let before = r.buf().expect("a frame").clone();
    assert!(w(&mut r));
    r.render(&scene, t0() + cadence * 5).expect("render");
    let after = r.buf().expect("a frame");
    assert!(
        region_diff(&before, after, 0, 0, before.width(), before.height()) > 1_000,
        "the fallback's half-blocks show the layer"
    );

    r.terminal.backend_mut().zoom(CELL);
    r.render(&scene, t0() + cadence * 6).expect("render");
    assert!(!r.offers_walkable_debug(), "the cutaway is back");
}

/// Whether `buf` holds no drawn cell: the screen a clear leaves.
fn blank(buf: &ratatui::buffer::Buffer) -> bool {
    buf.content().iter().all(|c| c.symbol() == " ")
}

/// Every cell of `buf` that names a kitty image.
fn placeholders(buf: &ratatui::buffer::Buffer) -> usize {
    buf.content()
        .iter()
        .filter(|c| c.symbol().starts_with(PLACEHOLDER))
        .count()
}

/// Switching to the half-blocks deletes the images kitty holds and clears
/// the screen, after which no cell names an image and nothing is sent;
/// switching back clears it again and sends every tile, on every protocol.
#[test]
fn a_look_switch_clears_the_screen_and_switching_back_sends_every_tile() {
    for protocol in [
        ImageProtocol::Kitty,
        ImageProtocol::Sixel,
        ImageProtocol::Iterm2,
    ] {
        let (mut r, wire) = painter(120, 40, protocol);
        let scene = office();
        let cadence = protocol.cadence();
        r.render(&scene, t0()).expect("render");
        let tiles = wire.take().matches(intro(protocol)).count();
        assert!(tiles > 0, "{protocol:?}: premise");
        r.set_look(LookKind::Classic).expect("switch");
        let deleted = wire.take().contains("\x1b_Ga=d,d=R");
        assert_eq!(deleted, protocol == ImageProtocol::Kitty, "{protocol:?}");
        assert!(
            blank(r.terminal.backend().inner.buffer()),
            "{protocol:?}: cleared"
        );
        r.render(&scene, t0() + cadence).expect("render");
        assert_eq!(
            wire.take(),
            "",
            "{protocol:?}: the half-blocks send nothing"
        );
        assert_eq!(placeholders(r.frame_buffer()), 0, "{protocol:?}");
        assert_eq!(r.drawn_look(), LookKind::Classic, "{protocol:?}");
        r.set_look(LookKind::Cutaway).expect("switch back");
        assert!(
            blank(r.terminal.backend().inner.buffer()),
            "{protocol:?}: cleared"
        );
        r.render(&scene, t0() + cadence * 2).expect("render");
        assert_eq!(
            wire.take().matches(intro(protocol)).count(),
            tiles,
            "{protocol:?}: every tile again"
        );
        assert_eq!(r.drawn_look(), LookKind::Cutaway, "{protocol:?}");
    }
}

/// A resize clears the screen too: the frame after it sends every tile at
/// once, inside the cadence.
#[test]
fn a_resize_sends_at_once_inside_the_cadence() {
    let (mut r, wire, screen) = on_screen(120, 40, ImageProtocol::Sixel);
    let scene = office();
    render_at(&mut r, &screen, &scene, t0());
    wire.take();
    r.terminal.backend_mut().resize(128, 44);
    render_at(
        &mut r,
        &screen,
        &scene,
        t0() + ImageProtocol::Sixel.cadence() / 2,
    );
    assert!(wire.take().contains(SIXEL));
}

/// A resize landing while a frame runs, after it fit the scene and before
/// ratatui redraws the screen it clears for the new size: the frame sends no
/// tile cut for the fit, which would stay over text ratatui's diff never
/// rewrites, whether its fit is new or the last frame's with every tile owed.
#[test]
fn a_resize_landing_mid_frame_sends_no_tile_cut_for_the_old_size() {
    let (cols, rows) = (120, 40);
    for (protocol, intro) in [
        (ImageProtocol::Sixel, SIXEL),
        (ImageProtocol::Iterm2, ITERM2),
    ] {
        for refit in [true, false] {
            // What the frame sends, the window shrinking as it runs or not.
            let sent = |mid_frame: bool| {
                let scene = office();
                let (mut r, wire) = painter(cols, rows, protocol);
                r.render(&scene, t0()).expect("render");
                if refit {
                    r.terminal.backend_mut().resize(cols - 4, rows - 2);
                } else {
                    r.redraw().expect("redraw");
                }
                if mid_frame {
                    r.terminal
                        .backend_mut()
                        .resize_mid_frame(cols - 8, rows - 4);
                }
                wire.take();
                r.render(&scene, t0() + protocol.cadence() / 2)
                    .expect("render");
                assert_eq!(r.drawn_look(), LookKind::Cutaway, "premise: {protocol:?}");
                wire.take()
            };
            assert!(
                sent(false).contains(intro),
                "premise: {protocol:?}, refit {refit}: the frame has tiles to send"
            );
            assert!(
                !sent(true).contains(intro),
                "{protocol:?}, refit {refit}: a tile cut for the fit"
            );
        }
    }
}

/// The frame after one a resize landed in, the window back at that frame's
/// fit, sends every tile at once, inside the cadence, whether or not that fit
/// was new: ratatui cleared the screen twice, while the fit and the size the
/// frames read stayed the same.
#[test]
fn a_window_back_at_its_fit_after_a_mid_frame_resize_gets_every_tile_at_once() {
    let (cols, rows) = (120, 40);
    for (protocol, intro) in [
        (ImageProtocol::Sixel, SIXEL),
        (ImageProtocol::Iterm2, ITERM2),
    ] {
        for size in [(cols, rows), (cols - 4, rows - 2)] {
            let scene = office();
            let cadence = protocol.cadence();
            let (mut r, wire, screen) = on_screen(cols, rows, protocol);
            render_at(&mut r, &screen, &scene, t0());
            r.terminal.backend_mut().resize(size.0, size.1);
            r.terminal
                .backend_mut()
                .resize_mid_frame(cols - 8, rows - 4);
            render_at(&mut r, &screen, &scene, t0() + cadence / 2);
            assert_eq!(r.drawn_look(), LookKind::Cutaway, "premise: {protocol:?}");
            r.terminal.backend_mut().resize(size.0, size.1);
            wire.take();
            let next = t0() + cadence * 3 / 4;
            render_at(&mut r, &screen, &scene, next);
            let fresh = {
                let (mut r, wire) = painter(size.0, size.1, protocol);
                r.render(&scene, next).expect("render");
                wire.take().matches(intro).count()
            };
            assert_eq!(
                wire.take().matches(intro).count(),
                fresh,
                "{protocol:?} at {size:?}: every tile at once"
            );
        }
    }
}

/// A redraw inside a strike's hold paints its first frame at once: the
/// screen it cleared shows no phase to wait for, so it is never left blank.
#[test]
fn a_redraw_is_never_held() {
    use crate::test_flash::{held_frames, storm_strike};
    let strike = storm_strike();
    let [dark, late, held, _] = held_frames(&strike);
    let (mut r, wire, screen) = on_screen(140, 60, ImageProtocol::Kitty);
    r.set_weather(strike.weather);
    r.set_motion(pixtuoid_scene::anim::Motion::Full);
    let scene = office();
    for at in [dark, late] {
        render_at(&mut r, &screen, &scene, at);
    }
    wire.take();
    r.redraw().expect("redraw");
    render_at(&mut r, &screen, &scene, held);
    let cells = r.terminal.backend().inner.buffer();
    assert!(
        cells.content().iter().any(|c| c.symbol() != " "),
        "painted, not left blank"
    );
    assert!(wire.take().contains(TRANSMIT), "its tiles sent");
}

/// A look switch inside a strike's hold paints its first frame at once: the
/// screen it cleared shows no phase to wait for, so neither look leaves it
/// blank.
#[test]
fn a_look_switch_is_never_held() {
    use crate::test_flash::{held_frames, storm_strike};
    let strike = storm_strike();
    let [dark, late, held, _] = held_frames(&strike);
    for to in [LookKind::Classic, LookKind::Cutaway] {
        let (mut r, wire, screen) = on_screen(140, 60, ImageProtocol::Kitty);
        r.set_weather(strike.weather);
        r.set_motion(pixtuoid_scene::anim::Motion::Full);
        let scene = office();
        if to == LookKind::Cutaway {
            r.set_look(LookKind::Classic).expect("premise: classic");
        }
        for at in [dark, late] {
            render_at(&mut r, &screen, &scene, at);
        }
        wire.take();
        r.set_look(to).expect("switch");
        render_at(&mut r, &screen, &scene, held);
        assert!(
            !blank(r.terminal.backend().inner.buffer()),
            "{to:?}: painted"
        );
        assert_eq!(r.drawn_look(), to);
        if to == LookKind::Cutaway {
            assert!(wire.take().contains(TRANSMIT), "sent");
        }
    }
}

/// The office moves as the look picked affords: a font zoom's fall back to
/// the half-blocks keeps the cutaway's motion, a switch takes the look's.
#[test]
fn the_office_moves_as_the_picked_look_affords() {
    use pixtuoid_scene::anim::Motion;
    let (mut r, _wire) = kitty(140, 60);
    let scene = office();
    let cadence = ImageProtocol::Kitty.cadence();
    let tiles = r.cutaway.take();
    r.set_looks(
        enum_map::enum_map! {
            LookKind::Cutaway => Motion::Calm,
            LookKind::Classic => Motion::Full,
        },
        tiles,
        LookKind::Cutaway,
    );
    assert_eq!(r.chrome.motion, Motion::Calm);
    r.render(&scene, t0()).expect("render");
    r.terminal.backend_mut().zoom(CellSize {
        w: CELL.w / 2,
        h: CELL.h / 2,
    });
    r.render(&scene, t0() + cadence).expect("render");
    assert_eq!(r.drawn_look(), LookKind::Classic, "premise: the fall back");
    assert_eq!(r.chrome.motion, Motion::Calm, "the cutaway is still picked");
    r.terminal.backend_mut().zoom(CELL);
    r.set_look(LookKind::Classic).expect("switch");
    assert_eq!(r.chrome.motion, Motion::Full);
}

/// The run's panels over a config at `path`, its picker's look row `look`.
fn panels_at(path: &Path, look: Option<LookKind>) -> crate::panels::ui_state::UiState {
    let mut ui = crate::panels::ui_state::UiState::new(
        normal_theme(),
        crate::panels::welcome::WelcomeUi::from_detected(&[]),
        path.with_extension("sock"),
        None,
        crate::doctor::DriftSeen::default(),
    );
    ui.saved.look = look;
    ui
}

/// Press `code` over `r` as the TUI's loop does: through the shared
/// dispatch and applier, the config at `path`.
fn press(
    r: &mut TuiRenderer<Window>,
    ui: &mut crate::panels::ui_state::UiState,
    path: &Path,
    code: crossterm::event::KeyCode,
) {
    fn no_respawn(_: &crate::audio::AudioHandle, _: f32) {}
    let action = crate::panels::dispatch_key(
        code,
        crossterm::event::KeyModifiers::NONE,
        ui.modal(),
        crate::panels::FloorNav {
            n_floors: 1,
            current_floor: 0,
            in_transition: false,
        },
    );
    let (landing, mut landed) = tokio::sync::mpsc::unbounded_channel();
    let saves = crate::panels::Saves::spawn(path.to_path_buf(), landing).expect("a save thread");
    let mut audio_ctl = crate::audio::AudioController::new_with(
        crate::config::AudioConfig {
            muted: true,
            volume: 1.0,
        },
        saves.clone(),
        no_respawn,
    );
    crate::panels::apply_key_action(
        action,
        &mut crate::panels::KeyCtx {
            ui,
            host: r,
            audio_ctl: &mut audio_ctl,
            config_path: path,
            connected: &crate::runtime::ConnectedSources::new(Default::default()),
            snapshot: &SceneState::uniform(4),
            now: t0(),
            respawn: no_respawn,
            saves: &saves,
            focus: |_| panic!("a look key focuses nothing"),
            job_tx: &tokio::sync::mpsc::unbounded_channel().0,
            run_job: |_| panic!("a look key changes no source"),
        },
    );
    // The stand-in panics on its own thread, which fails no test.
    assert!(ui.running_job.is_none(), "a look key starts no job");
    for outcome in crate::panels::noted::saved(&saves, &mut landed) {
        ui.note_save(outcome);
    }
}

/// Esc reverts the look the picker previewed: a cutaway run back in the
/// cutaway, its tiles sent again, and nothing written.
#[test]
fn esc_reverts_a_previewed_look() {
    use crossterm::event::KeyCode;
    let tmp = tempfile::tempdir().expect("tempdir");
    let path = tmp.path().join("config.toml");
    let (mut r, wire) = kitty(140, 60);
    let mut ui = panels_at(&path, Some(LookKind::Cutaway));
    let scene = office();
    let cadence = ImageProtocol::Kitty.cadence();
    r.render(&scene, t0()).expect("render");
    press(&mut r, &mut ui, &path, KeyCode::Char('t'));
    press(&mut r, &mut ui, &path, KeyCode::Right);
    r.render(&scene, t0() + cadence).expect("render");
    assert_eq!(r.drawn_look(), LookKind::Classic, "premise: previewed");
    wire.take();
    press(&mut r, &mut ui, &path, KeyCode::Esc);
    assert_eq!(ui.modal().appearance, None);
    assert_eq!(ui.saved.look, Some(LookKind::Cutaway));
    r.render(&scene, t0() + cadence * 2).expect("render");
    assert_eq!(r.drawn_look(), LookKind::Cutaway);
    assert!(wire.take().contains(TRANSMIT), "the tiles sent again");
    assert!(!path.exists(), "a cancel writes nothing");
}

/// A run that booted in the cutaway keeps its look row when a font zoom
/// leaves the cutaway no fit: the row says Cutaway, the look picked, while
/// the frame paints the half-blocks, and a commit keeps that pick, which a
/// plain launch starts in; picking the classic writes it.
#[test]
fn a_cutaway_a_zoom_leaves_unfit_is_still_the_rows_pick() {
    use crossterm::event::KeyCode;
    let tmp = tempfile::tempdir().expect("tempdir");
    let path = tmp.path().join("config.toml");
    let (mut r, _wire) = kitty(140, 60);
    let mut ui = panels_at(&path, Some(LookKind::Cutaway));
    let scene = office();
    let cadence = ImageProtocol::Kitty.cadence();
    r.render(&scene, t0()).expect("render");
    r.terminal.backend_mut().zoom(CellSize {
        w: CELL.w / 2,
        h: CELL.h / 2,
    });
    r.render(&scene, t0() + cadence).expect("render");
    assert_eq!(r.drawn_look(), LookKind::Classic, "premise: no fit");
    let row = |ui: &crate::panels::ui_state::UiState| ui.modal().appearance.and_then(|a| a.look);
    press(&mut r, &mut ui, &path, KeyCode::Char('t'));
    assert_eq!(row(&ui), Some(LookKind::Cutaway), "the row shows the pick");
    for (key, look) in [
        (KeyCode::Right, LookKind::Classic),
        (KeyCode::Left, LookKind::Cutaway),
    ] {
        press(&mut r, &mut ui, &path, key);
        assert_eq!(row(&ui), Some(look));
    }
    r.render(&scene, t0() + cadence * 2).expect("render");
    assert_eq!(r.drawn_look(), LookKind::Classic, "still no fit");
    press(&mut r, &mut ui, &path, KeyCode::Enter);
    let look = |path: &Path| crate::config::load(path, &mut Vec::new()).look;
    assert_eq!(
        look(&path),
        None,
        "auto, which starts in the cutaway, stays"
    );
    press(&mut r, &mut ui, &path, KeyCode::Char('t'));
    press(&mut r, &mut ui, &path, KeyCode::Right);
    press(&mut r, &mut ui, &path, KeyCode::Enter);
    assert_eq!(look(&path).as_deref(), Some("classic"));
    assert_eq!(r.look, LookKind::Classic);
}

/// The pacing reports name what drew each frame: the cutaway's protocol at
/// the scale it last fit, a font zoom's refit included, and the half-blocks
/// where a zoom leaves the cutaway no fit.
#[test]
fn the_pacing_label_follows_what_drew_each_frame() {
    let (mut r, _wire) = kitty(140, 60);
    let out = crate::tui::FrameOut::new(Wire::default(), false);
    r.present_through(out.clone());
    r.set_looks(
        enum_map::EnumMap::default(),
        Some(TileCutaway::new(
            plan(
                140,
                60,
                crate::graphics::Route::direct(ImageProtocol::Kitty, true),
            ),
            Box::new(out),
        )),
        LookKind::Cutaway,
    );
    let scene = office();
    let cadence = ImageProtocol::Kitty.cadence();
    let half_blocks = crate::jank::Painter {
        look: "classic",
        scale: 1,
        tmux: false,
        terminal: Some("ghostty".into()),
        sync: true,
    };
    r.painted_by(half_blocks.clone());
    let label = |r: &TuiRenderer<Window>| (r.jank.painter().look, r.jank.painter().scale);
    r.render(&scene, t0()).expect("render");
    let (look, scale) = label(&r);
    assert_eq!(look, "kitty");
    let cutaway = r.jank.painter();
    assert_eq!(
        (cutaway.terminal.as_deref(), cutaway.sync, cutaway.tmux),
        (Some("ghostty"), true, true),
        "the half-blocks' terminal and sync, the route's tmux"
    );
    r.terminal.backend_mut().zoom(CellSize {
        w: CELL.w * 2,
        h: CELL.h * 2,
    });
    r.render(&scene, t0() + cadence).expect("render");
    let (look, zoomed) = label(&r);
    assert_eq!(look, "kitty");
    assert!(
        zoomed > scale,
        "refit at the zoomed cell: {zoomed} after {scale}"
    );
    r.terminal.backend_mut().zoom(CellSize {
        w: CELL.w / 2,
        h: CELL.h / 2,
    });
    r.render(&scene, t0() + cadence * 2).expect("render");
    assert_eq!(*r.jank.painter(), half_blocks, "the fall back draws");
}

/// The frame a font zoom falls back on opens the half-blocks' pacing
/// window, its time included: that window spans at least its slowest frame.
#[test]
fn a_fall_back_frame_is_inside_the_window_it_opens() {
    let scene = office();
    let logged = crate::test_capture::capture(|| {
        let (mut r, _wire) = kitty(140, 60);
        r.painted_by(crate::jank::Painter {
            look: "classic",
            scale: 1,
            ..Default::default()
        });
        r.render(&scene, t0()).expect("render");
        r.terminal.backend_mut().zoom(CellSize {
            w: CELL.w / 2,
            h: CELL.h / 2,
        });
        r.render(&scene, t0() + ImageProtocol::Kitty.cadence())
            .expect("render");
        r.finish_pacing();
    });
    let field = |line: &str, key: &str| -> f64 {
        let at = line.find(&format!(" {key}=")).expect("logged") + key.len() + 2;
        line[at..]
            .split_whitespace()
            .next()
            .and_then(|v| v.parse().ok())
            .expect("a number")
    };
    let classic = logged
        .lines()
        .filter(|l| l.contains("frame pacing"))
        .find(|l| l.contains("look=\"classic\""))
        .expect("the half-blocks' window");
    assert!(
        field(classic, "span_ms") >= field(classic, "max"),
        "{classic}"
    );
}

/// The renderer the TUI's boot hands `plan`, each look moving as `motions`
/// says, its transmits on the returned wire.
fn booted(
    plan: crate::graphics::Plan,
    motions: enum_map::EnumMap<LookKind, pixtuoid_scene::anim::Motion>,
) -> (TuiRenderer<Window>, Wire) {
    let mut r = TuiRenderer::new(
        Terminal::new(Window::new(140, 60)).expect("terminal"),
        normal_theme(),
        vec![],
        pack_arc(),
    );
    let wire = Wire::default();
    let out = crate::tui::FrameOut::new(wire.clone(), false);
    r.present_through(out.clone());
    crate::tui::paint_plan(&mut r, (plan, motions), &out);
    (r, wire)
}

/// A run that names the classic over a terminal that draws the cutaway
/// boots in the classic, moving as the classic does and sending nothing,
/// and keeps the cutaway it can switch to; a terminal with no cutaway boots
/// in the classic whatever the plan starts in.
#[test]
fn a_named_classic_boots_in_the_classic_with_the_cutaway_at_hand() {
    use pixtuoid_scene::anim::Motion;
    let motions = enum_map::enum_map! {
        LookKind::Cutaway => Motion::Calm,
        LookKind::Classic => Motion::Full,
    };
    let cutaway = plan(
        140,
        60,
        crate::graphics::Route::direct(ImageProtocol::Kitty, false),
    );
    let scene = office();
    let cadence = ImageProtocol::Kitty.cadence();
    let (mut r, wire) = booted(
        crate::graphics::Plan::ClassicNamed {
            cutaway: Some(cutaway),
        },
        motions,
    );
    assert_eq!((r.look, r.chrome.motion), (LookKind::Classic, Motion::Full));
    r.render(&scene, t0()).expect("render");
    assert_eq!(wire.take(), "", "the classic sends nothing");
    r.set_look(LookKind::Cutaway).expect("switch");
    r.render(&scene, t0() + cadence).expect("render");
    assert!(wire.take().contains(TRANSMIT), "the cutaway at hand");
    assert_eq!(r.chrome.motion, Motion::Calm);

    let (r, _) = booted(
        crate::graphics::Plan::Classic {
            reason: crate::graphics::ClassicReason::NoAnswer,
        },
        motions,
    );
    assert_eq!(r.look, LookKind::Classic);
    let mut r = r;
    r.set_looks(motions, None, LookKind::Cutaway);
    assert_eq!(r.look, LookKind::Classic, "no cutaway to start in");
}

/// A floor's published seats never outnumber the desks a look the run can
/// return to draws: on a cell whose cutaway seats fewer than the
/// classic, neither a classic preview nor a zoom that leaves the cutaway no
/// fit publishes more than the cutaway holds, so the zoom back shows every
/// agent seated.
#[test]
fn seats_never_outnumber_the_desks_of_a_look_to_return_to() {
    let cell = CellSize { w: 6, h: 12 };
    let (cols, rows) = (120, 40);
    let mut r = TuiRenderer::new(
        Terminal::new(Window::new(cols, rows)).expect("terminal"),
        normal_theme(),
        vec![],
        pack_arc(),
    );
    r.terminal.backend_mut().zoom(cell);
    let area = crate::tui::renderer::scene_rect(Rect::new(0, 0, cols, rows)).as_size();
    let fit = cutaway_fit(cell, area, pack_arc().max_density_variant()).expect("fits");
    let out = crate::tui::FrameOut::new(Wire::default(), false);
    r.present_through(out.clone());
    r.set_looks(
        enum_map::EnumMap::default(),
        Some(TileCutaway::new(
            crate::graphics::CutawayPlan {
                fit,
                route: crate::graphics::Route::direct(ImageProtocol::Kitty, false),
                cell,
                window_cell: None,
                chosen: crate::graphics::Chosen::Answer,
            },
            Box::new(out),
        )),
        LookKind::Cutaway,
    );
    let only = |look, office| {
        let mut offices = enum_map::EnumMap::default();
        offices[look] = Some(office);
        crate::runtime::floor_capacities(&offices)
    };
    let cutaway = only(LookKind::Cutaway, fit.logical());
    let (w, h) = crate::tui::renderer::scene_buf_size(cols, rows);
    let classic = only(LookKind::Classic, pixtuoid_scene::layout::Size { w, h });
    assert!(
        classic.iter().zip(&cutaway).any(|(c, k)| c > k),
        "premise: the classic seats more here"
    );
    let (caps, held) = tokio::sync::watch::channel([0; pixtuoid_core::state::MAX_FLOORS]);
    let mut sweep = crate::tui::FloorCapacitySweep::new();
    let scene = office();
    let cadence = ImageProtocol::Kitty.cadence();
    let mut frame = |r: &mut TuiRenderer<Window>, n: u32, note: &str| {
        r.render(&scene, t0() + cadence * n).expect("render");
        sweep.publish(r.seat_extents(), None, &caps);
        for (i, (&seats, &desks)) in held.borrow().iter().zip(&cutaway).enumerate() {
            assert!(seats <= desks, "{note}: floor {i} seats {seats} of {desks}");
        }
    };
    frame(&mut r, 0, "the cutaway");
    r.set_look(LookKind::Classic).expect("preview");
    frame(&mut r, 1, "the classic previewed");
    r.set_look(LookKind::Cutaway).expect("cancel");
    frame(&mut r, 2, "back");
    r.terminal.backend_mut().zoom(CellSize { w: 2, h: 4 });
    frame(&mut r, 3, "a zoom with no fit");
    assert_eq!(r.drawn_look(), LookKind::Classic, "premise: no fit");
    r.terminal.backend_mut().zoom(cell);
    frame(&mut r, 4, "the zoom back");
    assert_eq!(r.drawn_look(), LookKind::Cutaway);
}
