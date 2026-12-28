//! Headless office → `RgbBuffer` rendering for the `pixtuoid floating` desktop window.

use pixtuoid_core::state::SceneState;
use pixtuoid_scene::sprite::RgbBuffer;

use pixtuoid_scene::floor::{Conditions, FloorInputs, OfficeSession, PetInputs};
use pixtuoid_scene::footer::{FooterInputs, FooterModel, build_footer};
use pixtuoid_scene::interact::{Gesture, Pointer, Pressed};
use pixtuoid_scene::look::RenderInputs;
use pixtuoid_scene::render_scale::PixelFit;
use pixtuoid_scene::screen::Screen;

use crate::panels::ui_state::RenderFrames;

/// Renders the live office to a reusable `RgbBuffer`. One per window — keeping it
/// alive across frames is what keeps walks/poses continuous (no walk-flash).
#[derive(Debug)]
pub struct OfficeRenderer {
    session: OfficeSession,
    /// The configured pets: each floor shows the one its seed picks.
    pets: Vec<pixtuoid_scene::pet::Pet>,
    /// The left button's gesture over the office.
    pointer: Pointer,
    /// Ambient-audio gateway. Inert unless installed.
    audio: crate::audio::AudioHandle,
    /// What the window shows, its physical pixels the hold's shape, and what
    /// a pointer finds there through the fit it was drawn at.
    screen: Screen<(u32, u32), PixelFit>,
    /// What the last frame was drawn under, for its frame report.
    note: Option<pixtuoid_scene::look::FrameNote>,
}

impl OfficeRenderer {
    /// A renderer drawing with `pack`.
    pub fn new(pack: std::sync::Arc<pixtuoid_scene::pack::OfficeArt>) -> Self {
        Self {
            session: OfficeSession::new(pack),
            pets: Vec::new(),
            pointer: Pointer::default(),
            audio: crate::audio::AudioHandle::disabled(),
            screen: Screen::on(pixtuoid_scene::screen::monotonic()),
            note: None,
        }
    }

    /// The pets each floor picks its own from.
    pub fn set_pets(&mut self, pets: Vec<pixtuoid_scene::pet::Pet>) {
        self.pets = pets;
    }

    /// [`OfficeSession::showing_pets`] of this window's pets at `now`.
    pub(crate) fn showing_pets(&self, now: std::time::SystemTime) -> PetInputs<'_> {
        self.session.showing_pets(&self.pets, now)
    }

    /// [`OfficeSession::pet`].
    pub(crate) fn pet(&mut self, kind: pixtuoid_scene::pet::PetKind, now: std::time::SystemTime) {
        self.session.pet(kind, now);
    }

    /// Which floor shows, and the slide under way.
    pub(crate) fn nav(&self) -> &pixtuoid_scene::floor::FloorNav {
        self.session.nav()
    }

    /// The floors the last frame's scene filled.
    pub(crate) fn n_floors(&self) -> usize {
        self.session.n_floors()
    }

    pub(crate) fn navigate(&mut self, target: usize, now: std::time::SystemTime) {
        self.session.navigate(target, now);
    }

    /// [`OfficeSession::until_next_paint`].
    pub(crate) fn until_next_paint(
        &self,
        wall: std::time::SystemTime,
    ) -> Option<std::time::Duration> {
        self.session.until_next_paint(wall)
    }

    pub(crate) fn set_audio(&mut self, audio: crate::audio::AudioHandle) {
        self.audio = audio;
    }

    /// Feed the audio a frame of the office without drawing one
    /// ([`OfficeSession::hear`]), in `scene` at `now` under `conditions`.
    pub(crate) fn hear(
        &mut self,
        scene: &SceneState,
        conditions: Conditions,
        now: std::time::SystemTime,
    ) {
        self.audio.frame(self.session.hear(scene, conditions, now));
    }

    /// Render the office's floor showing, or its slide to another, into the
    /// owned buffer in `at`'s look, the office `at`'s logical extent, with no
    /// footer row subtracted. `frame.world.scene` is the FULL scene, which the
    /// office projects onto each floor. `None` when the floor showing can't
    /// lay out.
    pub(crate) fn render(&mut self, at: PixelFit, frame: WindowFrame<'_>) -> Option<&RgbBuffer> {
        let WindowFrame {
            world,
            theme,
            gateway,
            dim,
        } = frame;
        let gap = theme.surface.bg_fallback;
        let drawn = self.session.render(
            at.look(
                pixtuoid_scene::look::LookKind::Cutaway,
                pixtuoid_scene::look::WorldText::Baked,
            ),
            RenderInputs {
                world,
                theme,
                viewport: at.logical().into(),
                gateway,
                debug_walkable: false,
                dim,
            },
            &self.pets,
            gap,
        );
        // Composed even when disabled or muted: `AudioObserver::frame`'s contract.
        self.audio.frame(drawn.audio);
        self.note = drawn.note;
        self.buf()
    }

    /// Render the next frame at `at` for the window on screen, `window`
    /// physical pixels, and whether it ([`buf`](Self::buf)) is to show: not
    /// when the flash hold keeps it back, so the window keeps the last. A
    /// frame shown is [`presented`](Self::presented) once it shows.
    pub fn render_live(
        &mut self,
        at: PixelFit,
        frame: WindowFrame<'_>,
        window: (u32, u32),
    ) -> bool {
        self.render(at, frame);
        self.session
            .picture()
            .is_some_and(|picture| self.screen.admit(&picture, window, at, None).written())
    }

    /// The last frame's pixels, `None` before the first.
    pub fn buf(&self) -> Option<&RgbBuffer> {
        Some(self.session.picture()?.pixels())
    }

    /// Count the frame just painted in `jank`, `total` long, `present` of it
    /// presenting, with the session's dirt and note.
    pub(crate) fn record(
        &self,
        jank: &mut crate::jank::Jank,
        total: std::time::Duration,
        present: std::time::Duration,
        now: std::time::Instant,
    ) {
        let send = crate::jank::FrameSend {
            dirty: crate::jank::Painted::from(self.dirty()),
            ..crate::jank::FrameSend::default()
        };
        jank.record(total, present, Some(send), self.note, now);
    }

    /// The frame [`render_live`](Self::render_live) last handed out finished
    /// presenting just now.
    pub fn presented(&mut self) {
        self.screen.landed();
    }

    /// The fit the frame on screen was drawn at; `None` before one shows.
    pub(crate) fn shown_fit(&self) -> Option<PixelFit> {
        self.screen.shown().map(|shown| *shown.geometry())
    }

    /// A left press at `cursor` (physical px) in a `window`-sized window:
    /// resize from the bottom-right corner, else the pointer's — on what the
    /// frame on screen shows there, a click or a drag follows ([`Pointer`]) —
    /// else, on the bare office or a fixture, or before a frame shows, drag
    /// the frameless window.
    pub fn press_at(
        &mut self,
        cursor: (f64, f64),
        window: (u32, u32),
        pressing: Pressing,
    ) -> Press {
        let Some(at) = self.shown_fit() else {
            return Press::Drag;
        };
        let Under::Office(hit) = under(&self.screen, cursor, window, pressing.scale_factor) else {
            // As any press does: a carry whose release never came ends here.
            self.cancel_pointer();
            return Press::Resize;
        };
        let unit = unit_at(cursor, at);
        // A wander of the slop crosses as many unit edges as the units it
        // spans, rounded up, and a `Slop` lifts on reaching its count.
        let slop_px = DRAG_SLOP_DIP * pressing.scale_factor;
        let units = ((slop_px / f64::from(at.scale().get())).ceil() as u16).saturating_add(1);
        let slop = pixtuoid_scene::interact::Slop { x: units, y: units };
        let petting = self.session.showing_pets(&self.pets, pressing.now).petting;
        let down = self.pointer.down(hit, unit, slop, petting);
        if let Some(ended) = &down.ended {
            self.session.grip(ended);
        }
        match down.pressed {
            Pressed::Something => Press::Pointer,
            Pressed::Bare => Press::Drag,
        }
    }

    /// The pointer's shape at `cursor` in a `window`-sized window under the
    /// panels `modal`: a closed hand while it carries a figure, else the arrow
    /// under a panel, which takes every press, else what a press there does
    /// ([`cursor_for`]).
    pub(crate) fn cursor_icon(
        &self,
        cursor: (f64, f64),
        window: (u32, u32),
        modal: &crate::panels::ModalState,
        pressing: Pressing,
    ) -> winit::window::CursorIcon {
        if self.carrying() {
            winit::window::CursorIcon::Grabbing
        } else if modal.any_open() {
            winit::window::CursorIcon::Default
        } else {
            let petting = self.showing_pets(pressing.now).petting;
            let under = under(&self.screen, cursor, window, pressing.scale_factor);
            cursor_for(under, petting)
        }
    }

    /// End the pointer's gesture without a release, as when the window loses
    /// focus mid-drag; whether it set a figure down, which the window redraws.
    pub(crate) fn cancel_pointer(&mut self) -> bool {
        let ended = self.pointer.cancel();
        if let Some(gesture) = &ended {
            self.session.grip(gesture);
        }
        ended.is_some()
    }

    /// The pointer moved to `cursor` over the frame on screen; whether a
    /// figure it carries moved, which the window redraws.
    pub fn pointer_moved(&mut self, cursor: (f64, f64)) -> bool {
        let Some(at) = self.shown_fit() else {
            return false;
        };
        let gesture = self.pointer.moved(unit_at(cursor, at));
        if let Some(gesture) = &gesture {
            self.session.grip(gesture);
        }
        gesture.is_some()
    }

    /// The press released at `cursor` over the frame on screen: the click's
    /// action, the mouse ladder's to carry out; a figure carried is set down.
    pub fn release(&mut self, cursor: (f64, f64)) -> Option<pixtuoid_scene::hit::HitAction> {
        let at = self.shown_fit().and_then(|at| unit_in(cursor, at));
        match self.pointer.up(at)? {
            Gesture::Click(action) => Some(action),
            gesture => {
                self.session.grip(&gesture);
                None
            }
        }
    }

    /// Whether the pointer carries a figure.
    pub(crate) fn carrying(&self) -> bool {
        self.pointer.carrying()
    }

    /// Whether a pointer `cursor_in` the window shows its tooltip under
    /// `panels`: not over a figure in hand, nor over the office under a panel.
    pub(crate) fn tooltip_shows(
        &self,
        cursor_in: bool,
        panels: &crate::panels::OverlayFrame<'_>,
    ) -> bool {
        cursor_in && !self.carrying() && !panels.any_open()
    }

    /// What the frame on screen shows the pointer at `cursor` (physical px).
    pub(crate) fn hit_at(&self, cursor: (f64, f64)) -> Option<pixtuoid_scene::hit::SceneHit<'_>> {
        hit_in(&self.screen, cursor)
    }

    /// What the last frame rendered, drawn at `at`, shows the pointer at
    /// `cursor`: the tooltip the window sets over it.
    pub fn drawn_hit_at(
        &self,
        cursor: (f64, f64),
        at: PixelFit,
    ) -> Option<pixtuoid_scene::hit::SceneHit<'_>> {
        let area = unit_bounds(unit_at(cursor, at));
        self.session.picture()?.hits()?.at(area, None)
    }

    /// Where the last frame may differ from the one rendered before it.
    pub(crate) fn dirty(&self) -> &pixtuoid_scene::look::Dirty {
        self.session
            .picture()
            .map_or(&pixtuoid_scene::look::Dirty::All, |picture| picture.dirty())
    }

    /// The status-footer model for the current scene, with the office's
    /// `F{floor}/{floors}` and `frames`' warning and keys. `budget` is the caller's column budget ([`footer_budget`](super::overlays::footer_budget) at
    /// the live width).
    pub fn footer(
        &self,
        scene: &SceneState,
        budget: u16,
        audio_audible: bool,
        volume_flash: Option<u8>,
        frames: &RenderFrames,
    ) -> FooterModel {
        let floor_scene = self.session.footer_scene(scene);
        let inputs = FooterInputs::new(
            &floor_scene,
            crate::panels::widgets::footer_context(scene, audio_audible, volume_flash, frames),
        );
        build_footer(&inputs, budget)
    }
}

/// What a press at a window point lands on: the resize corner, else what the
/// frame on screen shows there. A press and the cursor both read it, so the
/// cursor shows what a press would do.
#[derive(Debug, Clone, Copy)]
enum Under<'a> {
    Corner,
    Office(Option<pixtuoid_scene::hit::SceneHit<'a>>),
}

/// What `cursor` (physical px) is over in a `window`-sized window showing
/// `screen`.
fn under<'a>(
    screen: &'a Screen<(u32, u32), PixelFit>,
    cursor: (f64, f64),
    window: (u32, u32),
    scale_factor: f64,
) -> Under<'a> {
    let corner_px = RESIZE_CORNER_DIP * scale_factor;
    // winit starts no resize on macOS (winit-0.30.13
    // `macos/window_delegate.rs:1179-1181`).
    if !cfg!(target_os = "macos") && super::geometry::near_resize_corner(cursor, window, corner_px)
    {
        Under::Corner
    } else {
        Under::Office(hit_in(screen, cursor))
    }
}

fn hit_in(
    screen: &Screen<(u32, u32), PixelFit>,
    cursor: (f64, f64),
) -> Option<pixtuoid_scene::hit::SceneHit<'_>> {
    let shown = screen.shown()?;
    shown.hit_at(unit_bounds(unit_at(cursor, *shown.geometry())))
}

/// What a press on `under` affords, as its cursor, in CSS UI 3's names
/// (<https://www.w3.org/TR/css-ui-3/#cursor>, which winit's `CursorIcon`
/// takes): a hand where a click acts, an open hand on a figure a press only
/// lifts, the resize arrow, else the arrow where a press drags the window.
fn cursor_for(
    under: Under<'_>,
    petting: Option<&pixtuoid_scene::pet::PetState>,
) -> winit::window::CursorIcon {
    use pixtuoid_scene::interact::Affordance;
    use winit::window::CursorIcon;
    match under {
        Under::Corner => CursorIcon::NwseResize,
        Under::Office(hit) => match Affordance::of(hit, petting) {
            Affordance { click: Some(_), .. } => CursorIcon::Pointer,
            Affordance { lift: Some(_), .. } => CursorIcon::Grab,
            Affordance { .. } => CursorIcon::Default,
        },
    }
}

/// What a left press does: [`OfficeRenderer::press_at`]'s answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Press {
    Resize,
    /// The pointer's: a click or a drag follows.
    Pointer,
    Drag,
}

/// How far, in logical px, a press may wander and still click: Android's
/// touch slop, "distance a touch can wander before we think the user is
/// scrolling" (`ViewConfiguration.TOUCH_SLOP`, 8 dips).
const DRAG_SLOP_DIP: f64 = 8.0;

/// What a press is made under, beside where: the display's scale factor and
/// the time.
#[derive(Debug, Clone, Copy)]
pub struct Pressing {
    pub scale_factor: f64,
    pub now: std::time::SystemTime,
}

/// The layout unit a frame drawn at `at` shows at `cursor`, or `None` off
/// the office.
pub(super) fn unit_in(cursor: (f64, f64), at: PixelFit) -> Option<pixtuoid_scene::layout::Point> {
    let unit = unit_at(cursor, at);
    (cursor.0 >= 0.0 && cursor.1 >= 0.0 && unit.x < at.logical().w && unit.y < at.logical().h)
        .then_some(unit)
}

/// The layout unit a frame drawn at `at` shows at `cursor` (physical px).
fn unit_at(cursor: (f64, f64), at: PixelFit) -> pixtuoid_scene::layout::Point {
    let unit = |px: f64| {
        (px.max(0.0) as u32 / u32::from(at.scale().get())).min(u32::from(u16::MAX)) as u16
    };
    pixtuoid_scene::layout::Point {
        x: unit(cursor.0),
        y: unit(cursor.1),
    }
}

fn unit_bounds(unit: pixtuoid_scene::layout::Point) -> pixtuoid_scene::layout::Bounds {
    pixtuoid_scene::layout::Bounds {
        x: unit.x,
        y: unit.y,
        width: 1,
        height: 1,
    }
}

/// How far, in logical px, from the bottom-right corner a press resizes.
const RESIZE_CORNER_DIP: f64 = 18.0;

/// One floor's frame for the window: a [`RenderInputs`] whose office extent
/// the window's [`window_geometry`](super::geometry::window_geometry) owns.
#[derive(Debug, Clone, Copy)]
pub struct WindowFrame<'a> {
    pub world: FloorInputs<'a, SceneState>,
    pub theme: &'static pixtuoid_scene::theme::Theme,
    pub gateway: Option<pixtuoid_core::state::DaemonState>,
    pub dim: pixtuoid_scene::look::Dim,
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use super::super::fixtures::{cutaway, density, frame, running_on, scene_with, window_1x};
    use super::super::geometry::{Zoom, window_geometry};
    use super::super::overlays::footer_budget;
    use super::*;
    use pixtuoid_scene::cutaway::glyph_cell;
    use pixtuoid_scene::floor::PetInputs;
    use pixtuoid_scene::sprite::Rgb;

    use pixtuoid_scene::layout::Size;
    use std::time::Duration;

    #[test]
    fn renders_a_sized_nonblank_office_buffer() {
        let scene = SceneState::new([8; pixtuoid_core::state::MAX_FLOORS]);
        let pack = std::sync::Arc::new(
            pixtuoid_scene::pack::load_bundled_pack().expect("bundled pack loads"),
        );
        let theme = pixtuoid_scene::theme::theme_by_name("normal").expect("normal theme exists");
        let now = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        let mut renderer = OfficeRenderer::new(pack);
        let buf = renderer
            .render(
                cutaway(Size { w: 160, h: 96 }),
                WindowFrame {
                    world: FloorInputs {
                        scene: &scene,
                        now,
                        conditions: Conditions::default(),
                        pets: PetInputs::default(),
                    },
                    theme,
                    gateway: None,
                    dim: pixtuoid_scene::look::Dim::NONE,
                },
            )
            .expect("a frame");
        let d = density().get();
        assert_eq!(
            (buf.width(), buf.height()),
            (160 * d, 96 * d),
            "the office at its densest art"
        );
        // `ensure_size` pre-fills with `bg_fallback` (non-black) BEFORE the painter runs,
        // so "any non-black pixel" would pass even if the painter no-op'd.
        let bg = theme.surface.bg_fallback;
        assert!(
            buf.as_slice()
                .iter()
                .any(|p| *p != Rgb { r: 0, g: 0, b: 0 } && *p != bg),
            "the painter draws office content beyond the cleared background"
        );
    }

    /// The window's office darkens under its modal's dim, as the TUI's does.
    #[test]
    fn the_window_dims_its_office_under_a_modal() {
        let scene = SceneState::new([8; pixtuoid_core::state::MAX_FLOORS]);
        let theme = pixtuoid_scene::theme::theme_by_name("normal").expect("normal theme exists");
        let now = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        let mut renderer = OfficeRenderer::new(crate::test_flash::pack_arc());
        let mut lit = |dim| -> u64 {
            let at = WindowFrame {
                dim,
                ..frame(&scene, theme, now)
            };
            renderer
                .render(cutaway(Size { w: 160, h: 96 }), at)
                .expect("a frame")
                .as_slice()
                .iter()
                .map(|p| u64::from(p.r) + u64::from(p.g) + u64::from(p.b))
                .sum()
        };
        let bright = lit(pixtuoid_scene::look::Dim::NONE);
        let dimmed = lit(pixtuoid_scene::look::Dim::from_brightness(0.4));
        assert!(2 * dimmed < bright, "dimmed={dimmed} vs bright={bright}");
    }

    /// An empty office's window, under `weather`, moving fully, its flashes
    /// held on a screen clock the test moves.
    struct Window {
        renderer: OfficeRenderer,
        scene: SceneState,
        conditions: Conditions,
        screen: pixtuoid_scene::screen::ManualClock,
        /// How long a present takes on the screen clock.
        present_takes: Duration,
        /// What the window shows.
        shown: RgbBuffer,
        /// The window's physical pixels.
        px: (u32, u32),
    }

    impl Window {
        fn new(weather: pixtuoid_scene::sky::WeatherPolicy) -> Self {
            let screen = pixtuoid_scene::screen::ManualClock::default();
            let mut renderer = OfficeRenderer::new(crate::test_flash::pack_arc());
            renderer.screen = Screen::on(screen.clock());
            Self {
                renderer,
                scene: SceneState::new([8; pixtuoid_core::state::MAX_FLOORS]),
                conditions: Conditions::default()
                    .with_weather(weather)
                    .with_motion(pixtuoid_scene::anim::Motion::Full),
                screen,
                present_takes: Duration::ZERO,
                shown: RgbBuffer::filled(0, 0, Rgb { r: 0, g: 0, b: 0 }),
                px: (160, 96),
            }
        }

        /// [`Self::new`], with a busy floor above the empty one to slide to.
        fn with_a_floor_above(weather: pixtuoid_scene::sky::WeatherPolicy) -> Self {
            let cap = 8;
            Self {
                scene: scene_with(vec![running_on("/p/upstairs.jsonl", 1, 0)], cap),
                ..Self::new(weather)
            }
        }

        /// What the window shows after its redraw at `now`, as `window.rs`
        /// presents it.
        fn present(&mut self, now: SystemTime) -> RgbBuffer {
            let theme = pixtuoid_scene::theme::theme_by_name("normal").expect("normal theme");
            self.screen.at(now);
            let live = self.renderer.render_live(
                cutaway(Size { w: 160, h: 96 }),
                WindowFrame {
                    world: FloorInputs {
                        scene: &self.scene,
                        now,
                        conditions: self.conditions,
                        pets: PetInputs::default(),
                    },
                    theme,
                    gateway: None,
                    dim: pixtuoid_scene::look::Dim::NONE,
                },
                self.px,
            );
            if let Some(frame) = self.renderer.buf().filter(|_| live) {
                self.shown = frame.clone();
                self.screen.advance(self.present_takes);
                self.renderer.presented();
            }
            self.shown.clone()
        }
    }

    /// The window's frame report says what its frame repainted and was drawn
    /// under, as the terminal's does: `pace-check --floating` reads both. The
    /// first frame repaints whole, the same one again nothing.
    #[test]
    fn the_windows_frame_report_says_what_its_frame_was_drawn_under() {
        let strike = crate::test_flash::storm_strike();
        let mut window = Window::new(strike.weather);
        let report = |window: &mut Window| {
            window.present(strike.start);
            crate::test_capture::capture(|| {
                let mut jank = crate::jank::Jank::new();
                let slow = Duration::from_secs(1);
                window
                    .renderer
                    .record(&mut jank, slow, Duration::ZERO, std::time::Instant::now());
            })
        };
        let first = report(&mut window);
        assert!(first.contains("strike=true"), "{first}");
        assert!(first.contains("dirty=\"all\""), "{first}");
        let again = report(&mut window);
        assert!(again.contains("dirty=\"unchanged\""), "{again}");
    }

    /// A pointer hits the frame on screen: while a strike phase holds the
    /// next frame back, an agent that frame no longer draws is still hit
    /// where the window shows it.
    #[test]
    fn a_held_frame_leaves_the_pointer_hitting_the_one_on_screen() {
        use crate::test_flash::{held_frames, storm_strike};
        use pixtuoid_scene::hit::HoverTarget;
        use pixtuoid_scene::hit::{HitAction, SceneHit};
        let strike = storm_strike();
        let [dark, late, held, _] = held_frames(&strike);
        let mut window = Window::new(strike.weather);
        let agent = running_on("/p/a.jsonl", 0, 0);
        let id = agent.agent_id;
        window.scene = scene_with(vec![agent], 16);
        window.present(dark);
        let before = window.present(late);
        let at = cutaway(Size { w: 160, h: 96 });
        let on_agent = (0..at.logical().h)
            .flat_map(|y| {
                (0..at.logical().w).map(move |x| (unit_centre(x, at), unit_centre(y, at)))
            })
            .find(|&cursor| {
                matches!(
                    window.renderer.hit_at(cursor),
                    Some(SceneHit::Figure(HoverTarget::Agent(a))) if *a == id
                )
            })
            .expect("the window shows the agent");
        window.scene = scene_with(vec![], 16);
        let shown = window.present(held);
        assert!(shown.as_slice() == before.as_slice(), "premise: held");
        assert!(
            matches!(
                window
                    .renderer
                    .hit_at(on_agent)
                    .and_then(|hit| hit.action(None)),
                Some(HitAction::Focus(a)) if a == id
            ),
            "the held frame drew no agent, but the window still shows it"
        );
        assert_eq!(
            window.renderer.drawn_hit_at(on_agent, at),
            None,
            "the tooltip reads the frame rendered, which drew none"
        );
    }

    /// The tooltip set over a frame reads that frame: the one just rendered.
    #[test]
    fn the_tooltip_reads_the_frame_rendered() {
        use pixtuoid_scene::hit::HoverTarget;
        use pixtuoid_scene::hit::SceneHit;
        let (renderer, at, _, _, id) = one_agent_office();
        let on_agent = agent_point(&renderer, at);
        assert!(matches!(
            renderer.drawn_hit_at(on_agent, at),
            Some(SceneHit::Figure(HoverTarget::Agent(a))) if *a == id
        ));
    }

    /// A window resized under a hold gets its frame at once: a screen of a new
    /// shape shows nothing to hold. The same frame unresized is held.
    #[test]
    fn a_resized_window_is_never_held() {
        use crate::test_flash::{held_frames, storm_strike};
        let strike = storm_strike();
        let [dark, late, held, _] = held_frames(&strike);
        for resized in [false, true] {
            let mut window = Window::new(strike.weather);
            window.present(dark);
            let before = window.present(late);
            if resized {
                window.px = (window.px.0 * 2, window.px.1 * 2);
            }
            let after = window.present(held);
            assert_eq!(after.as_slice() != before.as_slice(), resized);
        }
    }

    /// A phase holds the floor from when its present lands, not from when its
    /// redraw began: after a slow present, the next phase waits for the floor
    /// to pass on the screen clock, though its frame's own clock says it has.
    #[test]
    fn a_slow_presents_phase_holds_the_floor_from_when_it_lands() {
        use crate::test_flash::{SLOW, storm_strike};
        let floor = Duration::from_millis(pixtuoid_scene::anim::PHOTOSENSITIVE_PHASE_MIN_MS);
        let strike = storm_strike();
        let [first, second] = [strike.changes[0], strike.changes[1]];
        let mut window = Window::new(strike.weather);
        window.present(first - 2 * floor);
        window.present_takes = SLOW;
        let shown = window.present(first);
        let landed = window.screen.now();
        window.present_takes = Duration::ZERO;
        assert!(
            second.duration_since(first).expect("in order") >= floor,
            "the frame clock says the floor has passed"
        );
        assert!(
            window.present(second).as_slice() == shown.as_slice(),
            "held until the slow present's phase shows the floor"
        );
        let after = std::time::UNIX_EPOCH + landed + floor;
        assert!(
            window.present(after).as_slice() != shown.as_slice(),
            "shown once it has"
        );
    }

    /// Each phase of a strike stays on screen at least the photosensitive
    /// floor in the window, at its active cadence and each frame grid: from
    /// the frame that first shows it to the one that replaces it. A strike
    /// lifts the whole room, so a frame that changes most of the office's
    /// pixels is a change of phase.
    #[test]
    fn each_strike_phase_holds_the_floor_on_screen_in_the_window() {
        use crate::test_flash::{
            assert_each_phase_holds_the_floor, frame_grid, lead, storm_strike,
        };
        let strike = storm_strike();
        for (frame, offset) in frame_grid(pixtuoid_scene::anim::PAINT_FRAME) {
            let mut window = Window::new(strike.weather);
            let now = strike.start - lead(frame) + offset;
            let mut shown = window.present(now);
            let mut changed = Vec::new();
            for now in crate::test_flash::frames_after(now, frame, strike.end + lead(frame)) {
                let presented = window.present(now);
                let differ = presented
                    .as_slice()
                    .iter()
                    .zip(shown.as_slice())
                    .filter(|(a, b)| a != b)
                    .count();
                if 2 * differ > presented.as_slice().len() {
                    changed.push(now);
                }
                shown = presented;
            }
            let at = format!("a frame each {frame:?} from +{offset:?}");
            assert_each_phase_holds_the_floor(&changed, strike.changes.len(), &at);
        }
    }

    /// A starved neon's every catch, and every dark between, stays on screen
    /// at least the photosensitive floor in the window, at its active cadence
    /// and each frame grid. The pixels by the tube's west side change only
    /// with it.
    #[test]
    fn each_stutter_phase_holds_the_floor_on_screen_in_the_window() {
        use crate::test_flash::{
            assert_each_phase_holds_the_floor, frame_grid, lead, neon_tube, starved_stutter,
        };
        let stutter = starved_stutter();
        let in_tube = neon_tube();
        let tube = |buf: &RgbBuffer| -> Vec<Rgb> {
            (0..buf.height())
                .flat_map(|y| (0..buf.width()).map(move |x| (x, y)))
                .filter(|&(x, y)| in_tube(x, y))
                .map(|(x, y)| buf.get(x, y))
                .collect()
        };
        for (frame, offset) in frame_grid(pixtuoid_scene::anim::PAINT_FRAME) {
            let mut window = Window::new(stutter.weather);
            for at in stutter.setup {
                window.present(at);
            }
            let now = stutter.start - lead(frame) + offset;
            let mut shown = tube(&window.present(now));
            let mut changed = Vec::new();
            for now in crate::test_flash::frames_after(now, frame, stutter.end + lead(frame)) {
                let presented = tube(&window.present(now));
                if presented != shown {
                    changed.push(now);
                }
                shown = presented;
            }
            let at = format!("a frame each {frame:?} from +{offset:?}");
            assert_each_phase_holds_the_floor(&changed, stutter.changes.len(), &at);
        }
    }

    /// When a slide starts, against the frames
    /// [`assert_a_slide_holds_the_floor`] names.
    #[derive(Debug, Clone, Copy)]
    enum Slide {
        /// At `late`, after its frame: `held` is the slide's first.
        Starting,
        /// At the frame before `late`.
        Under,
        /// So it lands on `held`.
        Ending,
    }

    /// How long a floor slide takes, whichever floors it joins.
    fn slide_length() -> Duration {
        let mut probe = OfficeRenderer::new(crate::test_flash::pack_arc());
        probe.navigate(1, SystemTime::UNIX_EPOCH);
        let slide = probe.nav().transition().expect("a slide");
        Duration::from_millis(slide.duration_ms)
    }

    /// In `window` sliding to floor `to` as `slide` says, the phase from
    /// `changes[0]` holds the floor from `late`, its first frame a quarter
    /// floor before `changes[1]`: `held`, the next phase's first frame,
    /// waits, and the first frame the floor after `late` shows.
    fn assert_a_slide_holds_the_floor(
        window: &mut Window,
        changes: [SystemTime; 2],
        slide: Slide,
        to: usize,
    ) {
        let floor = Duration::from_millis(pixtuoid_scene::anim::PHOTOSENSITIVE_PHASE_MIN_MS);
        // A phase apart: a starved tube catches only across a step no longer
        // than its shortest catch.
        let [before, late] = changes.map(|change| change - floor / 4);
        let held = changes[1];
        let from = window.renderer.nav().current();
        // Where the window is, and the floor it slides to.
        let (starts, nav) = match slide {
            Slide::Starting => (late, [(from, None), (from, Some(to))]),
            Slide::Under => (before, [(from, Some(to)); 2]),
            Slide::Ending => (held - slide_length(), [(from, Some(to)), (to, None)]),
        };
        let [_, at_late, at_held, at_after] = [before, late, held, late + floor].map(|now| {
            if starts < now {
                window.renderer.navigate(to, starts);
            }
            let shown = window.present(now);
            let nav = window.renderer.nav();
            (
                shown,
                (nav.current(), nav.transition().map(|tr| tr.to_floor)),
            )
        });
        assert_eq!(
            [at_late.1, at_held.1],
            nav,
            "{slide:?}: where the window is"
        );
        assert!(
            at_held.0.as_slice() == at_late.0.as_slice(),
            "{slide:?}: held under the floor"
        );
        assert!(
            at_after.0.as_slice() != at_late.0.as_slice(),
            "{slide:?}: shown once it has"
        );
    }

    /// A strike lights both floors of a slide, so a phase holds the floor on
    /// a slide's first frame, under way, and on the first frame after.
    #[test]
    fn a_strike_phase_holds_the_floor_across_a_floor_slide() {
        let strike = crate::test_flash::storm_strike();
        for slide in [Slide::Starting, Slide::Under, Slide::Ending] {
            let mut window = Window::with_a_floor_above(strike.weather);
            assert_a_slide_holds_the_floor(
                &mut window,
                [strike.changes[0], strike.changes[1]],
                slide,
                1,
            );
        }
    }

    /// A starved neon's catch holds the floor as a slide leaves its floor,
    /// which is off screen by the slide's end.
    #[test]
    fn a_stutter_phase_holds_the_floor_as_a_slide_leaves_it() {
        let stutter = crate::test_flash::starved_stutter();
        for slide in [Slide::Starting, Slide::Under] {
            let mut window = Window::with_a_floor_above(stutter.weather);
            for at in stutter.setup {
                window.present(at);
            }
            assert_a_slide_holds_the_floor(
                &mut window,
                [stutter.changes[0], stutter.changes[1]],
                slide,
                1,
            );
        }
    }

    /// A starved neon's catch holds the floor as a slide arrives at its
    /// floor, on the first frame after the slide, which shows that floor
    /// whole.
    #[test]
    fn a_stutter_phase_holds_the_floor_as_a_slide_arrives_at_it() {
        let stutter = crate::test_flash::starved_stutter();
        let mut window = Window::with_a_floor_above(stutter.weather);
        let [emptied, starved] = stutter.setup;
        // The ground floor empties, and starves while the window is upstairs.
        window.present(emptied);
        window.renderer.navigate(1, emptied);
        window.present(starved);
        assert_a_slide_holds_the_floor(
            &mut window,
            [stutter.changes[0], stutter.changes[1]],
            Slide::Ending,
            0,
        );
    }

    /// A press acts on what the frame on screen shows under it: an agent's
    /// units hit that agent, a bare unit drags, and the bottom-right corner
    /// resizes.
    #[test]
    fn a_press_hits_what_the_frame_shows_there() {
        use pixtuoid_scene::hit::{HitAction, SceneHit};
        let (mut renderer, at, size, now, id) = one_agent_office();
        let centre = |u: u16| unit_centre(u, at);
        let (mut hit_agent, mut dragged, mut fixture_drags, mut on_agent) =
            (false, false, false, None);
        for y in 0..at.logical().h {
            for x in 0..at.logical().w {
                let cursor = (centre(x), centre(y));
                match renderer.press_at(
                    cursor,
                    size,
                    Pressing {
                        scale_factor: 1.0,
                        now,
                    },
                ) {
                    Press::Pointer => {
                        if let Some(HitAction::Focus(hit)) = renderer.release(cursor) {
                            assert_eq!(hit, id, "a click hit another agent");
                            hit_agent = true;
                            on_agent = Some(cursor);
                        }
                    }
                    Press::Drag => dragged = true,
                    Press::Resize => {}
                }
                if matches!(renderer.hit_at(cursor), Some(SceneHit::Furniture(_))) {
                    assert_eq!(
                        renderer.press_at(
                            cursor,
                            size,
                            Pressing {
                                scale_factor: 1.0,
                                now
                            }
                        ),
                        Press::Drag,
                        "a fixture holds the window"
                    );
                    fixture_drags = true;
                }
            }
        }
        assert!(hit_agent, "no click found the agent the frame drew");
        assert!(dragged, "no bare unit to drag the window by");
        assert!(fixture_drags, "the frame drew no labelled fixture");
        let corner = (f64::from(size.0) - 1.0, f64::from(size.1) - 1.0);
        assert_eq!(
            renderer.press_at(
                corner,
                size,
                Pressing {
                    scale_factor: 1.0,
                    now
                }
            ),
            if cfg!(target_os = "macos") {
                Press::Drag
            } else {
                Press::Resize
            }
        );
        // A press on the agent that moves lifts it, carries it, and sets it
        // down on release, which clicks nothing.
        let on_agent = on_agent.expect("the agent's unit");
        assert_eq!(
            renderer.press_at(
                on_agent,
                size,
                Pressing {
                    scale_factor: 1.0,
                    now
                }
            ),
            Press::Pointer
        );
        let away = (on_agent.0 + 10.0 * f64::from(at.scale().get()), on_agent.1);
        assert!(renderer.pointer_moved(away), "the move lifts it");
        assert!(renderer.carrying());
        assert_eq!(renderer.release(away), None, "a drop clicks nothing");
        assert!(!renderer.carrying());
        let help = RenderFrames {
            help_open: true,
            ..Default::default()
        };
        let closed = RenderFrames::closed().overlays(&[]);
        assert!(renderer.tooltip_shows(true, &closed));
        assert!(
            !renderer.tooltip_shows(true, &help.overlays(&[])),
            "no tooltip under a panel"
        );
        assert!(!renderer.tooltip_shows(false, &closed));
        renderer.press_at(
            on_agent,
            size,
            Pressing {
                scale_factor: 1.0,
                now,
            },
        );
        assert!(renderer.pointer_moved(away));
        assert!(!renderer.tooltip_shows(true, &closed), "nor in hand");
        // A carry whose release goes elsewhere is set down when the window
        // loses focus, or at the next press.
        renderer.press_at(
            on_agent,
            size,
            Pressing {
                scale_factor: 1.0,
                now,
            },
        );
        assert!(renderer.pointer_moved(away));
        assert!(
            renderer.cancel_pointer(),
            "focus lost mid-carry sets it down"
        );
        assert!(!renderer.carrying() && !renderer.cancel_pointer());
        renderer.press_at(
            on_agent,
            size,
            Pressing {
                scale_factor: 1.0,
                now,
            },
        );
        assert!(renderer.pointer_moved(away));
        renderer.press_at(
            corner,
            size,
            Pressing {
                scale_factor: 1.0,
                now,
            },
        );
        assert!(!renderer.carrying(), "the next press sets it down");
    }

    /// A press may wander [`DRAG_SLOP_DIP`] and still click, at a scale where
    /// that is one unit: from a unit's last pixel the wander crosses its
    /// edge, and a pixel more crosses the next.
    #[test]
    fn a_press_wanders_the_drag_slop_and_still_clicks() {
        let (mut renderer, at, size, now, _) = one_agent_office();
        let unit = f64::from(at.scale().get());
        let pressing = Pressing {
            scale_factor: unit / DRAG_SLOP_DIP,
            now,
        };
        let on_agent = agent_point(&renderer, at);
        let edge = ((on_agent.0 / unit).floor() + 1.0) * unit - 1.0;
        let wander = |px: f64| (edge + px, on_agent.1);
        let slop_px = DRAG_SLOP_DIP * pressing.scale_factor;
        assert_eq!(
            renderer.press_at(wander(0.0), size, pressing),
            Press::Pointer
        );
        assert!(!renderer.pointer_moved(wander(slop_px)), "lifted");
        assert!(renderer.release(wander(slop_px)).is_some(), "no click");
        renderer.press_at(wander(0.0), size, pressing);
        assert!(renderer.pointer_moved(wander(slop_px + 1.0)), "past it");
    }

    /// The footer counts the floor showing out of the whole office, beside its
    /// `F{floor}/{floors}`: one agent of four on the ground floor reads 1/4.
    #[test]
    fn the_footer_counts_the_floor_showing() {
        let cap = 16;
        let scene = scene_with(
            vec![
                running_on("/a/f0.jsonl", 0, 0),
                running_on("/a/f1a.jsonl", 1, 0),
                running_on("/a/f1b.jsonl", 1, 1),
                running_on("/a/f1c.jsonl", 1, 2),
            ],
            cap,
        );
        let pack = std::sync::Arc::new(
            pixtuoid_scene::pack::load_bundled_pack().expect("bundled pack loads"),
        );
        let theme = pixtuoid_scene::theme::theme_by_name("normal").expect("normal theme exists");
        let now = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        let mut renderer = OfficeRenderer::new(pack);
        renderer.render(
            cutaway(Size { w: 160, h: 96 }),
            WindowFrame {
                world: FloorInputs {
                    scene: &scene,
                    now,
                    conditions: Conditions::default(),
                    pets: PetInputs::default(),
                },
                theme,
                gateway: None,
                dim: pixtuoid_scene::look::Dim::NONE,
            },
        );
        let text: String = renderer
            .footer(&scene, u16::MAX, false, None, RenderFrames::closed())
            .segments
            .iter()
            .map(|s| s.text.as_str())
            .collect();
        assert!(text.contains("1/4"), "{text:?}");
    }

    #[test]
    fn floating_stems_count_only_the_rendered_floor() {
        let cap = 16;
        let scene = scene_with(
            vec![
                running_on("/a/f0.jsonl", 0, 0),
                running_on("/a/f1a.jsonl", 1, 0),
                running_on("/a/f1b.jsonl", 1, 1),
                running_on("/a/f1c.jsonl", 1, 2),
            ],
            cap,
        );
        let pack = std::sync::Arc::new(
            pixtuoid_scene::pack::load_bundled_pack().expect("bundled pack loads"),
        );
        let theme = pixtuoid_scene::theme::theme_by_name("normal").expect("normal theme exists");
        let now = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        let mut renderer = OfficeRenderer::new(pack);
        let (handle, rx) = crate::audio::AudioHandle::test_pair();
        renderer.set_audio(handle);
        renderer.render(
            cutaway(Size { w: 160, h: 96 }),
            WindowFrame {
                world: FloorInputs {
                    scene: &scene,
                    now,
                    conditions: Conditions::default(),
                    pets: PetInputs::default(),
                },
                theme,
                gateway: None,
                dim: pixtuoid_scene::look::Dim::NONE,
            },
        );
        let frames = crate::audio::drain_frames(&rx);
        assert!(!frames.is_empty(), "an enabled handle receives frames");
        let stems = frames.last().unwrap().stems;
        let moderate = pixtuoid_scene::audio::stem_levels(
            &pixtuoid_scene::tally::StateCounts {
                running: 1,
                requires_action: 0,
                idle: 0,
                exiting: 0,
                total: 1,
            },
            0.0,
        );
        assert_eq!(
            stems.typing, moderate.typing,
            "typing level must reflect the RENDERED floor's 1 running, not all 4"
        );
    }

    /// The window's footer says what the TUI's does: a source's death or
    /// this run's decode drift, from the one shared message.
    #[test]
    fn the_footer_shows_the_shared_warning_in_place_of_the_stats() {
        let renderer = OfficeRenderer::new(crate::test_flash::pack_arc());
        let mut scene = SceneState::new([8; pixtuoid_core::state::MAX_FLOORS]);
        let slot = running_on("/p/a.jsonl", 0, 0);
        scene.agents.insert(slot.agent_id, slot);
        let drifted = RenderFrames {
            warning: crate::panels::ui_state::footer_warning(&[], &[], false, &["cc"]),
            ..Default::default()
        };
        let budget = footer_budget(960, glyph_cell(2));
        let line = |frames| renderer.footer(&scene, budget, true, None, frames).text();
        let (calm, warned) = (line(RenderFrames::closed()), line(&drifted));
        assert!(warned.contains("decode drift: cc·"), "{warned}");
        assert!(!calm.contains("decode drift"), "{calm}");
    }

    /// The first of `budget` steps whose frame fires a printer or vending
    /// cue, an idle agent wandering an office drawn every two seconds, and
    /// heard undrawn just before step `heard_before`, if one is named.
    /// Deterministic: fixed agent id + a hand-stepped clock.
    fn first_appliance_cue(budget: u64, heard_before: Option<u64>) -> Option<u64> {
        use pixtuoid_scene::audio::OneShot;
        let theme = pixtuoid_scene::theme::theme_by_name("normal").expect("normal theme exists");
        let now0 = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        let mut idle = running_on("/w/wanderer.jsonl", 0, 0);
        idle.state = pixtuoid_core::state::ActivityState::Idle;
        let scene = scene_with(vec![idle], 16);
        let mut renderer = OfficeRenderer::new(crate::test_flash::pack_arc());
        let (handle, rx) = crate::audio::AudioHandle::test_pair();
        renderer.set_audio(handle);
        (0..budget).find(|&step| {
            let now = now0 + std::time::Duration::from_secs(2 * step);
            if heard_before == Some(step) {
                renderer.hear(&scene, Conditions::default(), now);
            }
            // 192x160: tall enough that the corridor hosts BOTH appliances
            // (the vending/printer height gates in layout::compute).
            renderer.render(
                cutaway(Size { w: 192, h: 160 }),
                WindowFrame {
                    world: FloorInputs {
                        scene: &scene,
                        now,
                        conditions: Conditions::default(),
                        pets: PetInputs::default(),
                    },
                    theme,
                    gateway: None,
                    dim: pixtuoid_scene::look::Dim::NONE,
                },
            );
            crate::audio::drain_frames(&rx)
                .into_iter()
                .flat_map(|f| f.events)
                .any(|e| matches!(e, OneShot::PrinterWhir | OneShot::VendingDrop))
        })
    }

    /// The frame drawn after the office was heard undrawn, as a window no
    /// longer occluded draws, fires no cue for an appliance reached
    /// meanwhile.
    #[test]
    fn a_frame_drawn_after_hearing_fires_no_stale_appliance_cue() {
        // A BUDGET, not part of the assertion: the wait rides random wander over live desk positions.
        let cue = first_appliance_cue(9_000, None)
            .expect("a wander through the appliance strip must fire a printer/vending cue");
        assert_eq!(first_appliance_cue(cue + 1, Some(cue)), None);
    }

    #[test]
    fn floating_door_chime_fires_only_for_rendered_floor_arrivals() {
        let cap = 16;
        let pack = std::sync::Arc::new(
            pixtuoid_scene::pack::load_bundled_pack().expect("bundled pack loads"),
        );
        let theme = pixtuoid_scene::theme::theme_by_name("normal").expect("normal theme exists");
        let mut now = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        let mut renderer = OfficeRenderer::new(pack);
        let (handle, rx) = crate::audio::AudioHandle::test_pair();
        renderer.set_audio(handle);

        let mut agents = vec![running_on("/d/f0.jsonl", 0, 0)];
        let scene = scene_with(agents.clone(), cap);
        renderer.render(
            cutaway(Size { w: 160, h: 96 }),
            WindowFrame {
                world: FloorInputs {
                    scene: &scene,
                    now,
                    conditions: Conditions::default(),
                    pets: PetInputs::default(),
                },
                theme,
                gateway: None,
                dim: pixtuoid_scene::look::Dim::NONE,
            },
        );
        crate::audio::drain_frames(&rx); // discard the priming frames

        agents.push(running_on("/d/f1-new.jsonl", 1, 0));
        let scene = scene_with(agents.clone(), cap);
        now += pixtuoid_scene::anim::PAINT_FRAME;
        renderer.render(
            cutaway(Size { w: 160, h: 96 }),
            WindowFrame {
                world: FloorInputs {
                    scene: &scene,
                    now,
                    conditions: Conditions::default(),
                    pets: PetInputs::default(),
                },
                theme,
                gateway: None,
                dim: pixtuoid_scene::look::Dim::NONE,
            },
        );
        let off_floor: Vec<_> = crate::audio::drain_frames(&rx)
            .into_iter()
            .flat_map(|f| f.events)
            .collect();
        assert!(
            off_floor.is_empty(),
            "a floor-1 walk-in must not chime the ground-floor window: {off_floor:?}"
        );

        agents.push(running_on("/d/f0-new.jsonl", 0, 1));
        let scene = scene_with(agents, cap);
        now += pixtuoid_scene::anim::PAINT_FRAME;
        renderer.render(
            cutaway(Size { w: 160, h: 96 }),
            WindowFrame {
                world: FloorInputs {
                    scene: &scene,
                    now,
                    conditions: Conditions::default(),
                    pets: PetInputs::default(),
                },
                theme,
                gateway: None,
                dim: pixtuoid_scene::look::Dim::NONE,
            },
        );
        let on_floor: Vec<_> = crate::audio::drain_frames(&rx)
            .into_iter()
            .flat_map(|f| f.events)
            .collect();
        assert!(
            on_floor.contains(&pixtuoid_scene::audio::OneShot::DoorChime),
            "a ground-floor walk-in must chime the floating window: {on_floor:?}"
        );
    }

    /// An office heard without being drawn, as an occluded window hears it,
    /// still chimes a walk-in.
    #[test]
    fn an_office_heard_undrawn_chimes_a_walk_in() {
        let cap = 16;
        let theme = pixtuoid_scene::theme::theme_by_name("normal").expect("normal theme exists");
        let now = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        let mut renderer = OfficeRenderer::new(crate::test_flash::pack_arc());
        let (handle, rx) = crate::audio::AudioHandle::test_pair();
        renderer.set_audio(handle);
        let mut agents = vec![running_on("/h/f0.jsonl", 0, 0)];
        let scene = scene_with(agents.clone(), cap);
        renderer.render(
            cutaway(Size { w: 160, h: 96 }),
            WindowFrame {
                world: FloorInputs {
                    scene: &scene,
                    now,
                    conditions: Conditions::default(),
                    pets: PetInputs::default(),
                },
                theme,
                gateway: None,
                dim: pixtuoid_scene::look::Dim::NONE,
            },
        );
        crate::audio::drain_frames(&rx); // discard the priming frames
        agents.push(running_on("/h/f0-new.jsonl", 0, 1));
        let scene = scene_with(agents, cap);
        renderer.hear(
            &scene,
            Conditions::default(),
            now + pixtuoid_scene::floor::REST_TICK,
        );
        let heard: Vec<_> = crate::audio::drain_frames(&rx)
            .into_iter()
            .flat_map(|f| f.events)
            .collect();
        assert!(
            heard.contains(&pixtuoid_scene::audio::OneShot::DoorChime),
            "{heard:?}"
        );
    }

    /// The pointer shows what a press there does, in CSS UI 3's names: a
    /// hand where a click acts, an open hand on a figure a press only lifts,
    /// the resize arrow in the corner, and the arrow where a press drags the
    /// window.
    #[test]
    fn the_cursor_shows_what_a_press_there_does() {
        use pixtuoid_core::source::daemon::DaemonInstanceKey;
        use pixtuoid_core::state::DaemonInstanceId;
        use pixtuoid_scene::hit::SceneHit;
        use pixtuoid_scene::hit::{HoverTarget, PetHover};
        use pixtuoid_scene::pet::{Pet, PetKind};
        use winit::window::CursorIcon;
        let now = std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let agent = HoverTarget::Agent(pixtuoid_core::AgentId::from_transcript_path("/p/a.jsonl"));
        let mascot = HoverTarget::Mascot(DaemonInstanceKey::new(
            "openclaw",
            DaemonInstanceId::new("18789").expect("non-empty"),
        ));
        let pet = HoverTarget::Pet(PetHover {
            kind: PetKind::Cat,
            centre: pixtuoid_scene::layout::Point { x: 0, y: 0 },
            anim: pixtuoid_scene::pack::Piece::CatSit,
        });
        let cats = [Pet::defaulted(PetKind::Cat)];
        let mut office = OfficeSession::new(crate::test_flash::pack_arc());
        assert!(office.pet(PetKind::Cat, now));
        let playing = office.showing_pets(&cats, now).petting;
        assert!(playing.is_some(), "premise: a petting plays");
        for (under, petting, want) in [
            (Under::Corner, None, CursorIcon::NwseResize),
            (
                Under::Office(Some(SceneHit::Figure(&agent))),
                None,
                CursorIcon::Pointer,
            ),
            (
                Under::Office(Some(SceneHit::Star)),
                None,
                CursorIcon::Pointer,
            ),
            (
                Under::Office(Some(SceneHit::Coffee)),
                None,
                CursorIcon::Pointer,
            ),
            (
                Under::Office(Some(SceneHit::Figure(&pet))),
                None,
                CursorIcon::Pointer,
            ),
            (
                Under::Office(Some(SceneHit::Figure(&pet))),
                playing,
                CursorIcon::Grab,
            ),
            (
                Under::Office(Some(SceneHit::Figure(&mascot))),
                None,
                CursorIcon::Grab,
            ),
            (
                Under::Office(Some(SceneHit::Furniture("plant"))),
                None,
                CursorIcon::Default,
            ),
            (Under::Office(None), None, CursorIcon::Default),
        ] {
            assert_eq!(
                cursor_for(under, petting),
                want,
                "{under:?}, petting {}",
                petting.is_some()
            );
        }
    }

    /// Before a frame shows, a press anywhere drags the frameless window, the
    /// corner included, and a move or release acts on nothing: a frame
    /// rendered but not yet presented shows nothing either.
    #[test]
    fn before_a_frame_shows_a_press_drags_the_window() {
        let (rendered, at, size, now, _) = one_agent_office();
        let fresh = OfficeRenderer::new(crate::test_flash::pack_arc());
        let mut unpresented = OfficeRenderer::new(crate::test_flash::pack_arc());
        let scene = scene_with(vec![running_on("/p/a.jsonl", 0, 0)], 16);
        let theme = pixtuoid_scene::theme::theme_by_name("normal").expect("normal theme");
        assert!(unpresented.render_live(at, frame(&scene, theme, now), size));
        let on_agent = agent_point(&rendered, at);
        let corner = (f64::from(size.0) - 1.0, f64::from(size.1) - 1.0);
        for mut renderer in [fresh, unpresented] {
            for cursor in [on_agent, corner] {
                let pressing = Pressing {
                    scale_factor: 1.0,
                    now,
                };
                assert_eq!(renderer.press_at(cursor, size, pressing), Press::Drag);
            }
            assert!(!renderer.pointer_moved(corner));
            assert_eq!(renderer.release(corner), None);
        }
    }

    /// Over the office drawn, the cursor reads what the frame shows: the hand
    /// on its agent, the resize arrow in the corner, as large on every screen,
    /// where a press can resize, a closed hand while a figure is carried, even
    /// under a panel, and the arrow under a panel.
    #[test]
    fn the_cursor_reads_the_frame_on_screen() {
        use winit::window::CursorIcon;
        let (mut renderer, at, size, now, _) = one_agent_office();
        let closed = crate::panels::ModalState::closed();
        let open = crate::panels::ModalState {
            help_open: true,
            ..crate::panels::ModalState::closed()
        };
        let icon = |r: &OfficeRenderer, cursor, modal: &crate::panels::ModalState| {
            let pressing = Pressing {
                scale_factor: 2.0,
                now,
            };
            r.cursor_icon(cursor, size, modal, pressing)
        };
        let on_agent = agent_point(&renderer, at);
        assert_eq!(icon(&renderer, on_agent, &closed), CursorIcon::Pointer);
        assert_eq!(icon(&renderer, on_agent, &open), CursorIcon::Default);
        let inset = 2.0 * RESIZE_CORNER_DIP;
        let corner = (f64::from(size.0) - inset, f64::from(size.1) - inset);
        let resizes = icon(&renderer, corner, &closed) == CursorIcon::NwseResize;
        assert_eq!(resizes, cfg!(not(target_os = "macos")));
        renderer.press_at(
            on_agent,
            size,
            Pressing {
                scale_factor: 1.0,
                now,
            },
        );
        let away = (on_agent.0 + 10.0 * f64::from(at.scale().get()), on_agent.1);
        assert!(renderer.pointer_moved(away), "the move lifts it");
        assert_eq!(icon(&renderer, away, &closed), CursorIcon::Grabbing);
        assert_eq!(icon(&renderer, away, &open), CursorIcon::Grabbing);
    }

    /// A petting upstairs leaves the cat downstairs to pet: back on the
    /// ground floor while it plays, the cursor there offers a click, its
    /// tooltip shows no cooldown, and a press pets it.
    #[test]
    fn a_petting_upstairs_leaves_the_cat_downstairs_to_pet() {
        use pixtuoid_scene::hit::{HitAction, HoverTarget, PetHover, SceneHit};
        use pixtuoid_scene::pet::{Pet, PetKind};
        let pack = crate::test_flash::pack_arc();
        let cap = 16;
        let scene = scene_with(
            vec![
                running_on("/p/down.jsonl", 0, 0),
                running_on("/p/up.jsonl", 1, cap),
            ],
            cap,
        );
        let theme = pixtuoid_scene::theme::theme_by_name("normal").expect("normal theme exists");
        let window = window_1x(960, 640);
        let at = window_geometry(window, pack.max_density_variant(), Zoom::default());
        let size = window.physical.into();
        let mut renderer = OfficeRenderer::new(pack);
        renderer.set_pets(vec![Pet::defaulted(PetKind::Cat)]);
        let show = |renderer: &mut OfficeRenderer, now| {
            assert!(renderer.render_live(at, frame(&scene, theme, now), size));
            renderer.presented();
        };
        let start = std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        show(&mut renderer, start);
        renderer.navigate(1, start);
        let slide = slide_length();
        let t0 = start + slide;
        show(&mut renderer, t0);
        renderer.pet(PetKind::Cat, t0);
        assert!(
            renderer.showing_pets(t0).petting.is_some(),
            "premise: the cat upstairs purrs"
        );
        renderer.navigate(0, t0);
        let t1 = t0 + slide;
        show(&mut renderer, t1);
        assert_eq!(renderer.nav().current(), 0, "premise: downstairs");
        let (on_cat, anim) = (0..at.logical().h)
            .flat_map(|y| {
                (0..at.logical().w).map(move |x| (unit_centre(x, at), unit_centre(y, at)))
            })
            .find_map(|cursor| match renderer.hit_at(cursor) {
                Some(SceneHit::Figure(&HoverTarget::Pet(PetHover { anim, .. }))) => {
                    Some((cursor, anim))
                }
                _ => None,
            })
            .expect("the window shows the cat downstairs");
        let pressing = Pressing {
            scale_factor: 1.0,
            now: t1,
        };
        let closed = crate::panels::ModalState::closed();
        assert_eq!(
            renderer.cursor_icon(on_cat, size, &closed, pressing),
            winit::window::CursorIcon::Pointer,
            "the cursor offers a click"
        );
        let hit = renderer.drawn_hit_at(on_cat, at).expect("the cat");
        assert_eq!(
            pixtuoid_scene::tooltip::for_hit(hit, &scene, t1, renderer.showing_pets(t1)),
            Some(pixtuoid_scene::tooltip::pet(
                PetKind::Cat,
                anim,
                false,
                PetKind::Cat.default_name()
            )),
            "the tooltip shows no cooldown"
        );
        assert_eq!(renderer.press_at(on_cat, size, pressing), Press::Pointer);
        assert_eq!(
            renderer.release(on_cat),
            Some(HitAction::Pet(PetKind::Cat)),
            "a press pets it"
        );
    }

    /// One agent's office drawn in a 960×640 window: the renderer, the fit
    /// it drew at, the window, the instant, and the agent.
    fn one_agent_office() -> (
        OfficeRenderer,
        PixelFit,
        (u32, u32),
        SystemTime,
        pixtuoid_core::AgentId,
    ) {
        let pack = std::sync::Arc::new(
            pixtuoid_scene::pack::load_bundled_pack().expect("bundled pack loads"),
        );
        let agent = running_on("/p/a.jsonl", 0, 0);
        let id = agent.agent_id;
        let scene = scene_with(vec![agent], 16);
        let theme = pixtuoid_scene::theme::theme_by_name("normal").expect("normal theme exists");
        let now = std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let window = window_1x(960, 640);
        let at = window_geometry(window, pack.max_density_variant(), Zoom::default());
        let mut renderer = OfficeRenderer::new(std::sync::Arc::clone(&pack));
        let size = window.physical.into();
        let live = renderer.render_live(
            at,
            WindowFrame {
                world: FloorInputs {
                    scene: &scene,
                    now,
                    conditions: Conditions::default(),
                    pets: PetInputs::default(),
                },
                theme,
                gateway: None,
                dim: pixtuoid_scene::look::Dim::NONE,
            },
            size,
        );
        assert!(live, "a frame to show");
        renderer.presented();
        (renderer, at, size, now, id)
    }

    /// The window px at the centre of layout unit `u` drawn at `at`.
    fn unit_centre(u: u16, at: PixelFit) -> f64 {
        f64::from(u) * f64::from(at.scale().get()) + f64::from(at.scale().get()) / 2.0
    }

    /// A window point on the agent the frame drew.
    fn agent_point(renderer: &OfficeRenderer, at: PixelFit) -> (f64, f64) {
        use pixtuoid_scene::hit::HitAction;
        (0..at.logical().h)
            .flat_map(|y| {
                (0..at.logical().w).map(move |x| (unit_centre(x, at), unit_centre(y, at)))
            })
            .find(|&cursor| {
                matches!(
                    renderer.hit_at(cursor).and_then(|hit| hit.action(None)),
                    Some(HitAction::Focus(_))
                )
            })
            .expect("the frame drew the agent")
    }
}
