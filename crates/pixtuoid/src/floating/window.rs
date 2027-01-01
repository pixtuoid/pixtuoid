//! The `winit` window for `pixtuoid floating`.
//!
//! `FloatingApp` is the `ApplicationHandler`: on `Resumed` it creates ONE
//! window + its GPU surface, renders the latest `watch`ed scene's
//! cutaway at the pack's densest art, composes it with the chrome, and presents it
//! upscaled a whole number of times ([`super::geometry::window_geometry`]).
//!
//! Platform glue — codecov-ignored; the testable seams are `floating::offscreen`
//! (render), `floating::overlays` and `floating::compose` (the chrome and the
//! frame), `floating::geometry` (the window/monitor rect math),
//! `floating::cadence` (the animation throttle), and `floating::lifecycle`
//! (the redraw's pacing, the window's saves and the exit order).

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use pixtuoid_scene::pack::OfficeArt;
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition};
use winit::event::{ElementState, MouseButton, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow};
use winit::window::{ResizeDirection, Window, WindowId, WindowLevel};

use super::geometry::{DESKTOP_UNIT, Monitor, ScaledWindow, Zoom};
use super::lifecycle::{SavedWindow, SizedBy};
use super::offscreen::{OfficeRenderer, WindowFrame};
use crate::config::{self, FloatingConfig};
use pixtuoid_scene::cutaway::chrome_cell;
use pixtuoid_scene::floor::{Conditions, FloorInputs, PetInputs};
use pixtuoid_scene::theme::Theme;

/// Wake reasons delivered to the winit loop from the background tokio pipeline.
#[derive(Debug, Clone)]
pub(crate) enum FloatingEvent {
    SceneChanged,
    /// wgpu reported a validation error or a lost device.
    GpuFailed(String),
    /// A quit signal ([`QuitArms`](crate::runtime::QuitArms)): quit as the close button does.
    Quit,
    /// Work a panel or a painter started off the loop landed.
    Landed(crate::panels::Landed),
}

pub(crate) struct FloatingApp {
    cfg: FloatingConfig,
    theme: &'static Theme,
    pack: std::sync::Arc<OfficeArt>,
    config_path: PathBuf,
    /// The panels, the pause (toggled by [`PAUSE`](crate::panels::keys::PAUSE)) and
    /// the theme picker, as the TUI holds them.
    ui: crate::panels::ui_state::UiState,
    /// The Sources panel's mutation seam, as the TUI's.
    connected: crate::runtime::ConnectedSources,
    /// Where a panel job or a save lands, which reaches the loop as
    /// [`FloatingEvent::Landed`].
    landing: crate::panels::LandedTx,
    saves: crate::panels::Saves,
    /// `None` until `resumed` opens the window.
    saved_window: Option<SavedWindow>,
    /// The modifier keys held, which a key is read with.
    modifiers: winit::keyboard::ModifiersState,
    /// What the frame on screen shows beside the office.
    presented: super::compose::Presented,
    /// The frames' times and janks, reported as the TUI's are.
    jank: crate::jank::Jank,
    /// How the office moves.
    motion: pixtuoid_scene::anim::Motion,
    renderer: OfficeRenderer,
    audio_ctl: crate::audio::AudioController,
    /// The pipeline inputs, held until `resumed` can supply the REAL window size
    /// (the `[floating]` config size is LOGICAL and would mis-seed on HiDPI).
    /// `take`n exactly once; `None` afterwards.
    boot: Option<super::PipelineBoot>,
    /// `--notify-ready`: say so on stdout once `boot` spawns.
    notify_ready: bool,
    /// The live pipeline — `None` until `resumed` boots it. `redraw` cannot
    /// reach that state because `resumed` sets `live` BEFORE `window` and
    /// `redraw`'s window guard runs first. Don't reorder those assignments.
    live: Option<super::LivePipeline>,
    /// The buffer size the floor capacities were last published for — capacity only
    /// changes with the window size, so re-publish only on a size change (not every frame).
    last_caps_size: Option<(u16, u16)>,
    /// The pointer's last position, in physical px.
    cursor: PhysicalPosition<f64>,
    /// Whether the pointer is over the window, where a hover shows its tooltip.
    cursor_in: bool,
    /// Whether the pointer last hovered something, so a move off it redraws
    /// once to drop its tooltip.
    hovered: bool,
    /// The cursor last set, so it is set only when it changes; `None` once
    /// the pointer leaves, whatever the OS showed meanwhile.
    cursor_icon: Option<winit::window::CursorIcon>,
    /// The animation-tick deadline — see [`super::cadence`] for why the redraw
    /// REQUEST (not just the wait) has to be gated on it.
    clock: super::cadence::FrameClock,
    /// How far the office is zoomed from its automatic scale.
    zoom: Zoom,
    /// The chrome over the office, each repainted only when it changed.
    overlays: super::overlays::OverlayLayers,
    window: Option<Arc<Window>>,
    gpu: Option<super::gpu::Gpu>,
    /// How a GPU failure reaches the loop: wgpu reports it from inside its
    /// own call, to a `Send + Sync + 'static` handler that cannot reach the
    /// app. `boot` is taken by `resumed`; the proxy outlives it.
    proxy: winit::event_loop::EventLoopProxy<FloatingEvent>,
    /// Why the window stopped, for [`super::run`] to return.
    failure: super::lifecycle::Stop,
}

/// What the run keeps beside the office: the config it persists to, its
/// audio, the log the Sources panel's drift history comes from, whether
/// this is the first run, which opens the onboarding, the drift the footer
/// names, and whether a launcher waits to hear the window is up.
pub(crate) struct Settings {
    pub(crate) config_path: PathBuf,
    pub(crate) audio: config::AudioConfig,
    pub(crate) log: crate::run_log::LogLocation,
    pub(crate) first_run: bool,
    pub(crate) drift: crate::doctor::DriftSeen,
    pub(crate) notify_ready: bool,
}

/// How the office looks and moves.
pub(crate) struct Appearance {
    pub(crate) theme: &'static Theme,
    pub(crate) motion: pixtuoid_scene::anim::Motion,
}

impl From<&Window> for ScaledWindow {
    fn from(window: &Window) -> Self {
        Self {
            physical: window.inner_size(),
            scale_factor: window.scale_factor(),
        }
    }
}

/// Move the window, or resize it from `corner`. A platform may refuse either
/// outside a real press, and the window then stays as it is.
fn move_or_resize(window: &Window, corner: Option<ResizeDirection>) {
    let _ = match corner {
        Some(corner) => window.drag_resize_window(corner),
        None => window.drag_window(),
    };
}

struct WindowOffice<'a> {
    renderer: &'a mut OfficeRenderer,
    window: &'a Window,
    /// Physical px.
    cursor: (f64, f64),
    now: std::time::SystemTime,
}

impl crate::panels::Office for WindowOffice<'_> {
    /// Resize from the corner, hand the pointer what the frame on screen
    /// shows under it (a click or a drag follows), or drag the window.
    fn press(&mut self) {
        use super::offscreen::Press;
        let size = self.window.inner_size();
        let press = self.renderer.press_at(
            self.cursor,
            (size.width, size.height),
            super::offscreen::Pressing {
                scale_factor: self.window.scale_factor(),
                now: self.now,
            },
        );
        match press {
            Press::Resize => move_or_resize(self.window, Some(ResizeDirection::SouthEast)),
            Press::Drag => move_or_resize(self.window, None),
            Press::Pointer => {}
        }
    }

    fn moved(&mut self) {
        if self.renderer.pointer_moved(self.cursor) {
            self.window.request_redraw();
        }
    }

    fn release(&mut self) -> Option<pixtuoid_scene::hit::HitAction> {
        self.renderer.release(self.cursor)
    }

    fn pet(&mut self, kind: pixtuoid_scene::pet::PetKind) {
        self.renderer.pet(kind, self.now);
    }
}

impl FloatingApp {
    pub(crate) fn new(
        cfg: FloatingConfig,
        Appearance { theme, motion }: Appearance,
        pack: OfficeArt,
        pets: Vec<pixtuoid_scene::pet::Pet>,
        Settings {
            config_path,
            audio,
            log,
            first_run,
            drift,
            notify_ready,
        }: Settings,
        boot: super::PipelineBoot,
    ) -> std::io::Result<Self> {
        let (landing, mut landed) = tokio::sync::mpsc::unbounded_channel();
        let saves = crate::panels::Saves::spawn(config_path.clone(), landing.clone())?;
        let audio_ctl = crate::audio::AudioController::new(audio, saves.clone());
        let pack = std::sync::Arc::new(pack);
        let mut renderer = OfficeRenderer::new(std::sync::Arc::clone(&pack));
        renderer.set_audio(audio_ctl.handle().clone());
        renderer.set_pets(pets);
        let proxy = boot.proxy.clone();
        let ui = crate::panels::ui_state::UiState::boot(crate::panels::ui_state::Boot {
            theme,
            first_run,
            config_path: &config_path,
            socket_path: boot.socket_path.clone(),
            log,
            drift,
            look: None,
        });
        let connected = boot.connected.clone();
        let landing_proxy = proxy.clone();
        boot.rt.spawn(async move {
            while let Some(arrived) = landed.recv().await {
                if landing_proxy
                    .send_event(FloatingEvent::Landed(arrived))
                    .is_err()
                {
                    break;
                }
            }
        });
        Ok(Self {
            cfg,
            theme,
            pack,
            config_path,
            ui,
            connected,
            landing,
            saves,
            saved_window: None,
            modifiers: winit::keyboard::ModifiersState::empty(),
            // Until `resumed` names the platform: presenting every frame is
            // safe on any.
            presented: super::compose::Presented::new(false),
            jank: crate::jank::Jank::new(),
            motion,
            renderer,
            audio_ctl,
            boot: Some(boot),
            notify_ready,
            live: None,
            last_caps_size: None,
            cursor: PhysicalPosition::new(0.0, 0.0),
            cursor_in: false,
            hovered: false,
            clock: super::cadence::FrameClock::new(Instant::now()),
            cursor_icon: None,
            zoom: cfg.zoom,
            overlays: super::overlays::OverlayLayers::default(),
            window: None,
            gpu: None,
            proxy,
            failure: super::lifecycle::Stop::default(),
        })
    }

    /// Why the window stopped, when it failed: its creation, its GPU's, or a
    /// GPU failure reported while it ran.
    pub(crate) fn into_failure(self) -> Option<anyhow::Error> {
        self.failure.into_inner()
    }

    fn request_redraw(&self) {
        if let Some(window) = &self.window {
            window.request_redraw();
        }
    }

    /// Show the cursor for what is under the pointer. A frame calls it too: a
    /// figure walks under a pointer at rest, and a carry ends on release.
    fn recursor(&mut self) {
        let Some(window) = &self.window else {
            return;
        };
        if !self.cursor_in || self.renderer.shown_fit().is_none() {
            return;
        }
        let size = window.inner_size();
        let icon = self.renderer.cursor_icon(
            (self.cursor.x, self.cursor.y),
            (size.width, size.height),
            &self.ui.modal(),
            super::offscreen::Pressing {
                scale_factor: window.scale_factor(),
                now: self.ui.now(),
            },
        );
        if self.cursor_icon != Some(icon) {
            self.cursor_icon = Some(icon);
            window.set_cursor(icon);
        }
    }

    /// Redraw when the pointer hovers something, or stops, so its tooltip
    /// follows within a move rather than at the next paint tick, which an
    /// idle office spaces a second apart.
    fn rehover(&mut self) {
        self.recursor();
        let hovered = self.cursor_in
            && self
                .renderer
                .hit_at((self.cursor.x, self.cursor.y))
                .is_some();
        // A shown tooltip follows the pointer, so it redraws on every move.
        if hovered || self.hovered {
            self.hovered = hovered;
            self.request_redraw();
        }
    }

    /// `event` at the pointer through the shared mouse ladder in the window's
    /// panel cells ([`super::overlays::mouse_ladder`]); `None` with no window.
    fn mouse(&mut self, event: crate::panels::PointerEvent) -> Option<crate::panels::ModalMouse> {
        let window = self.window.as_deref()?;
        let size = window.inner_size();
        let cursor = (self.cursor.x, self.cursor.y);
        let now = self.ui.now();
        let shown = self.renderer.shown_fit();
        let scene = self.live.as_ref().map(|l| Arc::clone(&l.scene_rx.borrow()));
        let mut office = WindowOffice {
            renderer: &mut self.renderer,
            window,
            cursor,
            now,
        };
        Some(super::overlays::mouse_ladder(
            &mut self.ui,
            event,
            cursor,
            (size.width, size.height),
            shown,
            &mut office,
            crate::panels::ClickCtx {
                scene: scene.as_deref(),
                focus: crate::focus::focus_slot,
                open: crate::open_url,
            },
        ))
    }

    fn press(&mut self) {
        use crate::panels::ModalMouse;
        match self.mouse(crate::panels::PointerEvent::Press) {
            Some(ModalMouse::Office) | None => {}
            // A panel the press did nothing in leaves the window to drag.
            Some(ModalMouse::Inert) => {
                if let Some(window) = &self.window {
                    move_or_resize(window, None);
                }
            }
            Some(ModalMouse::Took) => self.request_redraw(),
        }
    }

    /// The left button released: carry out its click.
    fn release(&mut self) {
        self.mouse(crate::panels::PointerEvent::Release);
        self.request_redraw();
    }

    /// A pressed key, through the TUI's dispatch and its panels; whether it
    /// asked to quit.
    fn key(&mut self, event: &winit::event::KeyEvent) -> bool {
        let Some(key) = super::input::key(&event.logical_key, self.modifiers) else {
            return false;
        };
        let Some(snapshot) = self.live.as_ref().map(|l| Arc::clone(&l.scene_rx.borrow())) else {
            return false;
        };
        let now = self.ui.now();
        super::input::press_key(
            key,
            event.repeat,
            &mut crate::panels::KeyCtx {
                ui: &mut self.ui,
                host: &mut super::input::WindowHost {
                    renderer: &mut self.renderer,
                    theme: &mut self.theme,
                    presented: &mut self.presented,
                },
                audio_ctl: &mut self.audio_ctl,
                config_path: &self.config_path,
                connected: &self.connected,
                snapshot: &snapshot,
                now,
                respawn: crate::audio::respawn,
                saves: &self.saves,
                focus: crate::focus::focus_slot,
                job_tx: &self.landing,
                run_job: crate::panels::run_job,
            },
        )
    }

    /// The office's weather, motion and pause, which every floor shares.
    fn conditions(&self) -> Conditions {
        Conditions {
            motion: self.motion,
            paused: self.ui.paused(),
            ..Conditions::default()
        }
    }

    fn paint(&mut self) {
        let started = Instant::now();
        let Some(window) = self.window.as_ref() else {
            return;
        };
        let size = ScaledWindow::from(&**window);
        let (win_w, win_h) = size.physical.into();
        if win_w == 0 || win_h == 0 {
            return; // a 0-area window: nothing to draw
        }
        let Some((scene, floor_caps)) = self
            .live
            .as_ref()
            .map(|l| (l.scene_rx.borrow().clone(), l.floor_caps.clone()))
        else {
            return;
        };
        let volume_flash = self.audio_ctl.tick(started);
        let no_output = self.audio_ctl.no_output(started);
        let audio_audible = self.audio_ctl.handle().is_audible();
        let at = super::geometry::window_geometry(size, self.pack.max_density_variant(), self.zoom);
        super::geometry::sync_floor_caps(
            &mut self.last_caps_size,
            &floor_caps,
            at.logical().w,
            at.logical().h,
        );
        // ONE clock read, so the overlays below annotate the frame actually rendered.
        let now = self.ui.now();
        let world = FloorInputs {
            scene: &*scene,
            now,
            conditions: self.conditions(),
            pets: PetInputs::default(),
        };
        let deaths = self
            .live
            .as_ref()
            .map(|l| l.deaths_rx.borrow().clone())
            .unwrap_or_default();
        let frames = self.ui.build_frames(now, &scene, &deaths, no_output);
        let live = self.renderer.render_live(
            at,
            WindowFrame {
                world,
                theme: self.theme,
                gateway: pixtuoid_scene::tally::office_gateway(&scene),
                dim: frames.onboarding.dim,
            },
            (win_w, win_h),
        );
        let Some(office) = self
            .renderer
            .buf()
            .filter(|o| live && o.width() > 0 && o.height() > 0)
        else {
            // Nothing rendered, or held: the window keeps the last frame, which
            // the next one's dirt is no longer measured against.
            if !live && self.renderer.buf().is_some() {
                self.clock.retry();
            }
            self.presented.stale();
            return;
        };
        let cursor = (self.cursor.x, self.cursor.y);
        let next = super::overlays::Overlays {
            window: (win_w, win_h),
            footer: self.renderer.footer(
                &scene,
                super::overlays::footer_budget(win_w as usize, chrome_cell(at)),
                audio_audible,
                volume_flash,
                &frames,
            ),
            tooltip: self
                .renderer
                .tooltip_shows(self.cursor_in, &super::overlays::window_panels(&frames))
                .then(|| self.renderer.drawn_hit_at(cursor, at))
                .flatten()
                .and_then(|hit| {
                    let pets = self.renderer.showing_pets(now);
                    pixtuoid_scene::tooltip::for_hit(hit, &scene, now, pets)
                })
                .map(|tip| (tip, (cursor.0 as i32, cursor.1 as i32))),
            panels: super::overlays::panels_grid(&frames, ((win_w, win_h), at), now, self.theme),
        };
        self.overlays.update(next, at, (self.theme, &*self.pack));
        let comp = super::compose::composition(
            office,
            super::compose::Change::from(self.renderer.dirty()),
            at,
            (win_w, win_h),
            &self.overlays,
        );
        if !self.presented.needs(&comp) {
            drop(comp);
            // The frame on screen is this one: its flash phase shows.
            self.renderer.presented();
            return;
        }
        let in_sync = self.presented.in_sync();
        // Until this one presents, the screen matches no frame rendered.
        self.presented.stale();
        let Some(gpu) = self.gpu.as_mut() else {
            return;
        };
        let presenting = Instant::now();
        let shown = gpu.present(&comp, in_sync);
        if shown {
            self.presented.shown(&comp);
        }
        drop(comp);
        if shown {
            self.renderer.presented();
        }
        let now = Instant::now();
        self.jank.painted_by(
            &crate::jank::Painter {
                look: "floating",
                scale: at.scale().get(),
                ..crate::jank::Painter::default()
            },
            started,
        );
        self.renderer
            .record(&mut self.jank, now - started, now - presenting, now);
    }

    /// The window moved or resized, or its office zoomed.
    fn window_changed(&mut self) {
        if let Some(saved) = &mut self.saved_window {
            saved.changed(Instant::now());
        }
    }

    fn save_window(&mut self) {
        let (Some(window), Some(saved)) = (&self.window, &mut self.saved_window) else {
            return;
        };
        saved.save(
            floating_save(window, self.zoom),
            sized_by(window),
            &self.saves,
        );
    }
}

fn sized_by(window: &Window) -> SizedBy {
    SizedBy::of(window.is_minimized(), || window.is_maximized())
}

/// `window` as the config keeps it, the office at `zoom`.
fn floating_save(window: &Window, zoom: Zoom) -> config::FloatingSave {
    let scale = window.scale_factor();
    let size = window.inner_size().to_logical::<u32>(scale);
    config::FloatingSave {
        geometry: config::FloatingGeometry {
            width: size.width,
            height: size.height,
            position: window
                .outer_position()
                .ok()
                .map(|p| DESKTOP_UNIT.spot(p, scale)),
        },
        zoom,
    }
}

impl super::lifecycle::Redraw for FloatingApp {
    fn jank(&mut self) -> &mut crate::jank::Jank {
        &mut self.jank
    }

    fn clock(&mut self) -> &mut super::cadence::FrameClock {
        &mut self.clock
    }

    fn request_redraw(&mut self) {
        FloatingApp::request_redraw(self);
    }

    fn hear(&mut self) {
        let Some(scene) = self.live.as_ref().map(|l| l.scene_rx.borrow().clone()) else {
            return;
        };
        self.audio_ctl.tick(Instant::now());
        self.renderer.hear(&scene, self.conditions(), self.ui.now());
    }

    fn paint(&mut self) {
        FloatingApp::paint(self);
    }

    /// The cursor reads the frame on screen, as a press does; the tooltip
    /// reads the frame just rendered.
    fn recursor(&mut self) {
        FloatingApp::recursor(self);
    }
}

impl super::lifecycle::Teardown for FloatingApp {
    fn persist(&mut self) {
        // A run shorter than a summary's window still reports its spread.
        self.jank.finish(Instant::now());
        self.save_window();
    }

    fn hide_window(&mut self) {
        if let Some(window) = &self.window {
            window.set_visible(false);
        }
    }

    // The surface holds its own clone of the window's `Arc`, so the window is
    // destroyed once both are dropped.
    fn release_surface(&mut self) {
        self.gpu = None;
        self.window = None;
    }

    fn stop_audio(&mut self) {
        self.audio_ctl.stop();
    }

    fn flush_saves(&mut self) {
        // Past the bound a stalled disk keeps them, as the quit's join does.
        let _ = self.saves.flush(crate::EXIT_WAIT);
    }
}

fn window_attributes(title_bar: bool) -> winit::window::WindowAttributes {
    let attrs = Window::default_attributes()
        .with_title("pixtuoid")
        .with_decorations(title_bar)
        .with_resizable(true)
        .with_window_level(WindowLevel::AlwaysOnTop);
    #[cfg(target_os = "macos")]
    let attrs = {
        use winit::platform::macos::WindowAttributesExtMacOS;
        attrs.with_has_shadow(true).with_titlebar_hidden(!title_bar)
    };
    #[cfg(target_os = "windows")]
    let attrs = {
        use winit::platform::windows::WindowAttributesExtWindows;
        // Keep the overlay unobtrusive but request a taskbar button to restore a minimized
        // titled window.
        attrs.with_skip_taskbar(!title_bar)
    };
    attrs
}

impl ApplicationHandler<FloatingEvent> for FloatingApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return; // already created — a re-resume must not spawn a second window
        }
        let min = super::geometry::min_window(self.pack.max_density_variant());
        let size = LogicalSize::new(self.cfg.width, self.cfg.height);
        let mut attrs = window_attributes(self.cfg.title_bar)
            .with_inner_size(size)
            .with_min_inner_size(min);
        let monitors = event_loop.available_monitors().map(|m| Monitor {
            position: m.position(),
            size: m.size(),
            scale: m.scale_factor(),
        });
        // A spot on a disconnected monitor would put the window out of reach.
        let spot = self
            .cfg
            .position
            .filter(|&spot| DESKTOP_UNIT.on_a_monitor(spot, size, monitors))
            .map(|spot| DESKTOP_UNIT.place(spot));
        if let Some(spot) = spot {
            // Request the saved screen at creation, even when correcting the position below.
            attrs = attrs.with_position(spot);
        }
        let window = match event_loop.create_window(attrs) {
            Ok(w) => Arc::new(w),
            Err(e) => {
                self.failure
                    .fail(anyhow::Error::new(e).context("creating the floating window"));
                event_loop.exit();
                return;
            }
        };
        #[cfg(target_os = "macos")]
        if let Some(spot) = spot {
            // with_position places the content on macOS (winit 0.30.13,
            // src/window.rs:237-241). Restore the outer corner to avoid title-bar drift.
            window.set_outer_position(spot);
        }
        let proxy = self.proxy.clone();
        let gpu = match super::gpu::Gpu::for_window(
            Arc::clone(&window),
            event_loop.owned_display_handle(),
            move |message| {
                let _ = proxy.send_event(FloatingEvent::GpuFailed(message));
            },
        ) {
            Ok(gpu) => gpu,
            Err(e) => {
                self.failure.fail(e.context(
                    "starting the floating window's GPU (`pixtuoid run` shows the office in the terminal)",
                ));
                event_loop.exit();
                return;
            }
        };
        // Seeded from the REAL window — the first PHYSICAL size there is, never the
        // logical config size (#803: buffer size is not monotone in scale factor).
        // Past the window/surface failure arms, so a failed boot binds no socket.
        // Pinned by `the_boot_seed_tracks_the_physical_window_not_the_logical_config`.
        if let Some(boot) = self.boot.take() {
            self.live = Some(boot.spawn(
                ScaledWindow::from(&*window),
                self.pack.max_density_variant(),
                self.zoom,
            ));
            // The first point the window, its GPU and the pipeline all exist.
            if self.notify_ready {
                super::say_ready(crate::cli_stdout());
            }
        }
        self.presented = super::compose::Presented::of_window(
            winit::raw_window_handle::HasWindowHandle::window_handle(&*window)
                .ok()
                .map(|h| h.as_raw()),
        );
        window.request_redraw();
        self.saved_window = Some(SavedWindow::new(
            floating_save(&window, self.zoom),
            sized_by(&window),
            config::FloatingGeometry {
                width: self.cfg.width,
                height: self.cfg.height,
                position: self.cfg.position,
            },
        ));
        self.window = Some(window);
        self.gpu = Some(gpu);
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: FloatingEvent) {
        match event {
            FloatingEvent::SceneChanged => self.request_redraw(),
            FloatingEvent::GpuFailed(message) => {
                let failure = anyhow::anyhow!(message).context(
                    "the floating window's GPU failed (start it again, or `pixtuoid run` shows the office in the terminal)",
                );
                if self.failure.fail(failure) {
                    event_loop.exit();
                }
            }
            FloatingEvent::Quit => event_loop.exit(),
            FloatingEvent::Landed(landed) => {
                crate::panels::land(&mut self.ui, landed);
                self.request_redraw();
            }
        }
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            // `is_synthetic: false`: winit fabricates a Pressed for every key
            // physically held when the window GAINS FOCUS (X11 + Windows). A
            // muted user holding the volume-up or mute key who clicks in would be
            // spuriously unmuted AND have it persisted.
            WindowEvent::KeyboardInput {
                event,
                is_synthetic: false,
                ..
            } if event.state == ElementState::Pressed => {
                if let Some(window) = &self.window
                    && let Some(zoom) = super::input::zoomed(
                        &event.logical_key,
                        self.modifiers,
                        self.zoom,
                        ScaledWindow::from(&**window),
                        self.pack.max_density_variant(),
                    )
                {
                    self.zoom = zoom;
                    window.request_redraw();
                    self.window_changed();
                    return;
                }
                if self.key(&event) {
                    event_loop.exit();
                    return;
                }
                self.request_redraw();
            }
            WindowEvent::ModifiersChanged(m) => self.modifiers = m.state(),
            WindowEvent::Occluded(occluded) => self.clock.set_occluded(occluded, Instant::now()),
            WindowEvent::RedrawRequested => super::lifecycle::redraw(self),
            // Windows gives a maximized window a new factor and no new size
            // (winit-0.30.13 `windows/event_loop.rs:2237-2280`).
            WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => {
                // winit sends no `Occluded` on Windows (winit-0.30.13
                // `event.rs:421`), and an office painted at a minimized window's
                // size could lose every desk.
                if cfg!(windows)
                    && let Some(window) = &self.window
                {
                    let minimized = window.is_minimized();
                    self.clock.set_minimized(minimized, Instant::now());
                }
                self.window_changed();
                self.request_redraw();
            }
            WindowEvent::Moved(_) => self.window_changed(),
            WindowEvent::CursorMoved { position, .. } => {
                self.cursor = position;
                self.cursor_in = true;
                self.mouse(crate::panels::PointerEvent::Move);
                self.rehover();
            }
            WindowEvent::CursorLeft { .. } => {
                self.cursor_in = false;
                self.cursor_icon = None;
                self.rehover();
            }
            // Its release goes elsewhere now: a figure in hand is set down.
            WindowEvent::Focused(false) => {
                if self.renderer.cancel_pointer()
                    && let Some(window) = &self.window
                {
                    window.request_redraw();
                }
            }
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Left,
                ..
            } => self.press(),
            WindowEvent::MouseInput {
                state: ElementState::Released,
                button: MouseButton::Left,
                ..
            } => self.release(),
            _ => {}
        }
    }

    /// The loop is ending, by a quit or by AppKit's terminate, which exits the
    /// process once this returns (winit-0.30.13 `macos/app_state.rs:166-171`).
    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        super::lifecycle::tear_down(self);
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let now = Instant::now();
        if self
            .saved_window
            .as_mut()
            .is_some_and(|saved| saved.rested(now))
        {
            self.save_window();
        }
        // The window's own overlays that move with the clock are motion the
        // office can't count.
        let until = if self.ui.overlay_moves() {
            None
        } else {
            self.renderer.until_next_paint(self.ui.wall())
        };
        // The redraw REQUEST rides the same deadline as the wait: requesting one
        // unconditionally here leaves winit a pending redraw, so `WaitUntil` never
        // sleeps and both cadences collapse to max-rate (see `super::cadence`).
        let (due, deadline) = self.clock.poll(now, until);
        event_loop.set_control_flow(ControlFlow::WaitUntil(deadline));
        if let Some(due) = due {
            super::lifecycle::wake(self, due);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_title_bar_is_opt_in_and_keeps_the_office_on_top() {
        for title_bar in [false, true] {
            let attrs = window_attributes(title_bar);
            assert_eq!(attrs.decorations, title_bar);
            assert!(attrs.resizable);
            assert_eq!(attrs.window_level, WindowLevel::AlwaysOnTop);
        }
    }
}
