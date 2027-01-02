//! What the window loop does around each redraw and at exit, and what it saves
//! when, apart from winit and the GPU, so a test drives it with fakes:
//! `FloatingApp` cannot be built without a live event loop.

use std::time::{Duration, Instant};

use super::cadence::{Due, FrameClock};
use crate::config::{self, FloatingSave, SaveOutcome, Setting};
use crate::jank::Jank;
use crate::panels::Saves;

/// What [`wake`] and [`redraw`] touch.
pub(super) trait Redraw {
    fn clock(&mut self) -> &mut FrameClock;
    fn jank(&mut self) -> &mut Jank;
    fn request_redraw(&mut self);
    /// Feed the audio what the office sounds like now, painting nothing.
    fn hear(&mut self);
    /// Paint one frame, recording it with [`Jank::record`] once it has tried to
    /// present.
    fn paint(&mut self);
    fn recursor(&mut self);
}

/// What a pass of the loop does about `due`. A hearing spends the due of a
/// paint whose redraw hasn't come, so that redraw is not late when it does.
pub(super) fn wake(app: &mut impl Redraw, due: Due) {
    match due {
        Due::Paint(at) => {
            app.jank().due_at(at);
            app.request_redraw();
        }
        Due::Hear => {
            app.jank().spend_due();
            app.hear();
        }
    }
}

/// One redraw: the frame, unless the window is occluded, then the cursor it
/// leaves under the pointer. Every way `paint` returns before it records, or
/// is skipped, skips `record`, which would have spent a scheduled redraw's
/// due, so it is spent here.
pub(super) fn redraw(app: &mut impl Redraw) {
    app.clock().answered();
    if !app.clock().occluded() {
        app.paint();
    }
    app.jank().spend_due();
    app.recursor();
}

/// What the loop's end saves and releases.
pub(super) trait Teardown {
    /// Save what outlives the run: the window's geometry and zoom, read
    /// while the window is still held, and the frames' last pacing summary.
    fn persist(&mut self);
    /// Take the window off screen now. Dropping it does not: winit queues the
    /// destroy for an event loop that never runs again.
    fn hide_window(&mut self);
    /// Release the window and the surface drawn onto it.
    fn release_surface(&mut self);
    /// Flush audio state and join the device thread, which can wait out a
    /// synthesis build ([`crate::audio::AudioHandle::shutdown`]).
    fn stop_audio(&mut self);
    /// Wait, at most [`EXIT_WAIT`](crate::EXIT_WAIT), for the saves the steps
    /// above queued: AppKit's terminate exits the process once this returns.
    fn flush_saves(&mut self);
}

/// The loop's end: the window is hidden before the audio join, so a quit does
/// not leave it up, frozen, while the device thread is waited out. Residual:
/// where winit cannot hide a window (Wayland,
/// [`winit::window::Window::set_visible`]) it stays until the process exits,
/// and macOS has closed it already.
pub(super) fn tear_down(parts: &mut impl Teardown) {
    parts.persist();
    parts.hide_window();
    parts.release_surface();
    parts.stop_audio();
    parts.flush_saves();
}

/// How long the window holds still before a change to it is saved, at the loop's
/// next pass: longer than the gaps between a drag's events (opinion), so a drag
/// is one write, and short, since a sign-out before it is over loses the change.
const SETTLE: Duration = Duration::from_secs(1);

/// The window as last given to [`Self::save`], written or not, and when to save
/// it next. The quit's save is not enough: winit's window procedure (winit-0.30.13
/// `windows/event_loop.rs:1116-2473`) has no arm for the `WM_ENDSESSION` a Windows
/// sign-out sends, after which [the session can end any time][end].
///
/// [end]: https://learn.microsoft.com/en-us/windows/win32/shutdown/wm-endsession
#[derive(Debug)]
pub(super) struct SavedWindow {
    /// At first the window as it opened, not as the config has it: the config
    /// may hold no place, and the one the OS gives then is not the user's to save.
    /// One the system sized as it opened, as [a Windows launcher can ask][show],
    /// starts from the config's size and place.
    ///
    /// [show]: https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-showwindow
    last: FloatingSave,
    /// Whether it ever changed from how it opened. One that didn't is not
    /// written: its quit would undo a move that a second office, open beside it,
    /// has saved since.
    touched: bool,
    due: Option<Instant>,
}

impl SavedWindow {
    /// A window the config holds as `configured`, that came as `opened`.
    pub(super) fn new(
        opened: FloatingSave,
        sized_by: SizedBy,
        configured: config::FloatingGeometry,
    ) -> Self {
        Self {
            last: sized_by.or_kept(opened, configured),
            touched: false,
            due: None,
        }
    }

    /// The window moved or resized, or its office zoomed, at `now`.
    pub(super) fn changed(&mut self, now: Instant) {
        self.due = Some(now + SETTLE);
    }

    /// Whether the window has held still since it changed, told once.
    pub(super) fn rested(&mut self, now: Instant) -> bool {
        self.due.take_if(|due| now >= *due).is_some()
    }

    /// Queue a save of `window` on `saves`, unless it never changed since it opened.
    pub(super) fn save(&mut self, window: FloatingSave, sized_by: SizedBy, saves: &Saves) {
        let window = sized_by.or_kept(window, self.last.geometry);
        self.touched |= window != self.last;
        self.last = window;
        if self.touched {
            saves.save(move |path| {
                let save = config::save_floating(path, &window);
                Some(SaveOutcome::of(Setting::Window, save))
            });
        }
    }
}

/// Who gave the window its size and place. The system's, while it holds the
/// window minimized or maximized as [`SizedBy::of`] says, are not saved. Any
/// other move or resize counts as the user's, a tiling window manager's included,
/// since winit's events tell only the new place or size (winit-0.30.13
/// `event.rs:160-168`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SizedBy {
    User,
    System,
}

impl SizedBy {
    /// The system, for a window minimized on Windows, which [parks it off every
    /// screen][parked], and for one maximized anywhere but macOS, whose size
    /// [Windows][maximized], the [Wayland compositor][set_maximized] or the X11
    /// window manager (opinion) sets. X11 only [unmaps a minimized one][iconic],
    /// and macOS keeps its frame (opinion, seen on macOS 27.4).
    ///
    /// On macOS `maximized` is not asked: a window the green button enlarged
    /// reopens at that size, and winit swaps a frameless window's style mask to
    /// answer (winit-0.30.13 `macos/window_delegate.rs:1192-1209`).
    ///
    /// [parked]: https://devblogs.microsoft.com/oldnewthing/20041028-00/?p=37453
    /// [maximized]: https://learn.microsoft.com/en-us/windows/win32/winmsg/window-features#minimized-maximized-and-restored-windows
    /// [set_maximized]: https://gitlab.freedesktop.org/wayland/wayland-protocols/-/raw/main/stable/xdg-shell/xdg-shell.xml
    /// [iconic]: https://www.x.org/releases/X11R7.7/doc/xorg-docs/icccm/icccm.html#Changing_Window_State
    pub(super) fn of(minimized: Option<bool>, maximized: impl FnOnce() -> bool) -> Self {
        let parked = cfg!(windows) && minimized == Some(true);
        if parked || (cfg!(not(target_os = "macos")) && maximized()) {
            Self::System
        } else {
            Self::User
        }
    }

    /// `window`, at the size and place `kept` where its own are the system's.
    fn or_kept(self, window: FloatingSave, kept: config::FloatingGeometry) -> FloatingSave {
        match self {
            Self::User => window,
            Self::System => FloatingSave {
                geometry: kept,
                ..window
            },
        }
    }
}

/// Why the window stopped: its first failure. wgpu reports each error as it
/// happens and `exit` stops the loop only after the event, so a follow-on
/// error (an invalid command buffer after the encoder error that caused it)
/// arrives too.
#[derive(Debug, Default)]
pub(super) struct Stop(Option<anyhow::Error>);

impl Stop {
    /// Hold `e` unless a failure is held already; whether it is the first.
    pub(super) fn fail(&mut self, e: anyhow::Error) -> bool {
        if self.0.is_some() {
            return false;
        }
        self.0 = Some(e);
        true
    }

    pub(super) fn into_inner(self) -> Option<anyhow::Error> {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::FloatingGeometry;
    use crate::floating::geometry::{DesktopSpot, Zoom};
    use crate::panels::Landed;
    use pixtuoid_scene::anim::PAINT_FRAME;

    struct Fake {
        clock: FrameClock,
        jank: Jank,
        log: Vec<&'static str>,
        presents: bool,
        /// When a recorded frame showed.
        shown_at: Instant,
    }

    impl Fake {
        /// A window that presents each frame two [`PAINT_FRAME`]s past `t0`.
        fn new(t0: Instant) -> Self {
            Self {
                clock: FrameClock::new(t0),
                jank: Jank::new(),
                log: Vec::new(),
                presents: true,
                shown_at: t0 + 2 * PAINT_FRAME,
            }
        }
    }

    impl Redraw for Fake {
        fn clock(&mut self) -> &mut FrameClock {
            &mut self.clock
        }
        fn jank(&mut self) -> &mut Jank {
            &mut self.jank
        }
        fn request_redraw(&mut self) {
            self.log.push("request");
        }
        fn hear(&mut self) {
            self.log.push("hear");
        }
        fn paint(&mut self) {
            self.log.push("paint");
            if self.presents {
                self.jank.record(
                    Duration::from_millis(1),
                    Duration::ZERO,
                    None,
                    None,
                    self.shown_at,
                );
            }
        }
        fn recursor(&mut self) {
            self.log.push("recursor");
        }
    }

    /// The pacing summary's line.
    fn pacing(logged: &str) -> &str {
        logged
            .lines()
            .find(|l| l.contains("frame pacing"))
            .unwrap_or_default()
    }

    /// A scheduled frame `paint` skipped spends its due: the redraw after it,
    /// which no schedule asked for, is not booked as scheduled or late.
    #[test]
    fn a_skipped_scheduled_frame_is_not_booked_against_the_next_redraw() {
        let t0 = Instant::now();
        let logged = crate::test_capture::capture(|| {
            let mut app = Fake::new(t0);
            app.presents = false;
            app.jank.due_at(t0);
            redraw(&mut app);
            assert_eq!(app.log, ["paint", "recursor"]);
            app.presents = true;
            redraw(&mut app);
            app.jank.finish(t0);
        });
        let line = pacing(&logged);
        assert!(line.contains("scheduled=0 "), "{line}");
        assert!(line.contains("hitch_ms=0.0 "), "{line}");
    }

    /// A frame that presents spends its due itself, so it still counts.
    #[test]
    fn a_presented_scheduled_frame_still_counts() {
        let logged = crate::test_capture::capture(|| {
            let t0 = Instant::now();
            let mut app = Fake::new(t0);
            wake(&mut app, Due::Paint(t0));
            redraw(&mut app);
            app.jank.finish(t0);
        });
        assert!(logged.contains("scheduled=1 "), "{logged}");
    }

    /// A redraw asked for while the window is occluded paints nothing, and
    /// spends the due of a frame scheduled before it was.
    #[test]
    fn an_occluded_redraw_paints_nothing_and_spends_its_due() {
        let t0 = Instant::now();
        let logged = crate::test_capture::capture(|| {
            let mut app = Fake::new(t0);
            app.clock.set_occluded(true, t0);
            app.jank.due_at(t0);
            redraw(&mut app);
            assert_eq!(app.log, ["recursor"]);
            app.clock.set_occluded(false, t0);
            redraw(&mut app);
            app.jank.finish(t0);
        });
        let line = pacing(&logged);
        assert!(line.contains("scheduled=0 "), "{line}");
    }

    /// A paint's redraw answers it, so the next one is painted too.
    #[test]
    fn a_redraw_answers_the_paint_that_asked_for_it() {
        let t0 = Instant::now();
        let mut app = Fake::new(t0);
        let (due, next) = app.clock.poll(t0, None);
        wake(&mut app, due.expect("the first paint"));
        redraw(&mut app);
        assert_eq!(app.log, ["request", "paint", "recursor"]);
        assert_eq!(app.clock.poll(next, None).0, Some(Due::Paint(next)));
    }

    /// A redraw held back while the loop hears in its place, as on Wayland
    /// behind another window, is no late frame when it comes.
    #[test]
    fn a_redraw_that_comes_after_a_hearing_is_not_booked_late() {
        let t0 = Instant::now();
        let logged = crate::test_capture::capture(|| {
            let mut app = Fake::new(t0);
            wake(&mut app, Due::Paint(t0));
            wake(&mut app, Due::Hear);
            redraw(&mut app);
            assert_eq!(app.log, ["request", "hear", "paint", "recursor"]);
            app.jank.finish(t0);
        });
        let line = pacing(&logged);
        assert!(line.contains("scheduled=0 "), "{line}");
    }

    #[derive(Default)]
    struct Parts {
        log: Vec<&'static str>,
    }

    impl Teardown for Parts {
        fn persist(&mut self) {
            self.log.push("persisted");
        }
        fn hide_window(&mut self) {
            self.log.push("window hidden");
        }
        fn release_surface(&mut self) {
            self.log.push("surface released");
        }
        fn stop_audio(&mut self) {
            self.log.push("audio join");
        }
        fn flush_saves(&mut self) {
            self.log.push("saves flushed");
        }
    }

    /// The geometry is saved while the window is still held, the window is
    /// hidden before the audio join starts, and the saves they queued are written last.
    #[test]
    fn the_run_persists_before_the_window_goes_and_hides_it_before_the_audio_join() {
        let mut parts = Parts::default();
        tear_down(&mut parts);
        assert_eq!(
            parts.log,
            [
                "persisted",
                "window hidden",
                "surface released",
                "audio join",
                "saves flushed"
            ]
        );
    }

    fn placed(x: i32, y: i32) -> FloatingSave {
        FloatingSave {
            geometry: FloatingGeometry {
                width: 500,
                height: 310,
                position: Some(DesktopSpot { x, y }),
            },
            zoom: Zoom::default(),
        }
    }

    fn configured() -> FloatingSave {
        placed(12, 34)
    }

    fn opened() -> FloatingSave {
        placed(56, 78)
    }

    fn moved() -> FloatingSave {
        placed(90, 91)
    }

    /// A window the config holds as [`configured`], that came as [`opened`], and
    /// the file its saves go to, absent until the first.
    struct Saving {
        saved: SavedWindow,
        saves: Saves,
        landed: tokio::sync::mpsc::UnboundedReceiver<Landed>,
        path: std::path::PathBuf,
        _dir: tempfile::TempDir,
    }

    impl Saving {
        fn new(sized_by: SizedBy) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("config.toml");
            let (landing, landed) = tokio::sync::mpsc::unbounded_channel();
            Self {
                saved: SavedWindow::new(opened(), sized_by, configured().geometry),
                saves: Saves::spawn(path.clone(), landing).expect("a save thread"),
                landed,
                path,
                _dir: dir,
            }
        }

        /// Queue a save of `window`, as the loop does.
        fn save(&mut self, window: FloatingSave, sized_by: SizedBy) {
            self.saved.save(window, sized_by, &self.saves);
        }

        /// Wait for the saves queued so far; whether each that tried to write did.
        fn written(&mut self) -> Vec<bool> {
            crate::panels::noted::saved(&self.saves, &mut self.landed)
                .into_iter()
                .map(|SaveOutcome { setting, written }| {
                    assert_eq!(setting, Setting::Window);
                    written
                })
                .collect()
        }

        /// The window the config holds.
        fn held(&self) -> FloatingSave {
            let held = config::resolve_floating(&config::load(&self.path, &mut Vec::new()));
            FloatingSave {
                geometry: held.geometry,
                zoom: held.zoom,
            }
        }
    }

    #[test]
    fn the_window_rests_once_a_settle_after_its_last_change() {
        let t0 = Instant::now();
        let mut saved = SavedWindow::new(opened(), SizedBy::User, configured().geometry);
        saved.changed(t0);
        let dragged = t0 + SETTLE / 2;
        saved.changed(dragged);
        assert!(!saved.rested(t0 + SETTLE), "it changed half a settle ago");
        assert!(saved.rested(dragged + SETTLE));
        assert!(!saved.rested(dragged + 2 * SETTLE), "told once");
    }

    #[test]
    fn a_window_as_it_opened_is_not_written() {
        let mut saving = Saving::new(SizedBy::User);
        saving.save(opened(), SizedBy::User);
        assert!(saving.written().is_empty());
    }

    #[test]
    fn a_window_whose_save_failed_is_saved_again() {
        let mut saving = Saving::new(SizedBy::User);
        std::fs::write(&saving.path, "not = [valid").unwrap();
        saving.save(moved(), SizedBy::User);
        assert_eq!(saving.written(), [false]);
        std::fs::remove_file(&saving.path).unwrap();
        saving.save(moved(), SizedBy::User);
        assert_eq!(saving.written(), [true]);
    }

    #[test]
    fn a_window_the_system_sized_keeps_the_users_size_and_place_and_saves_its_zoom() {
        let zoom = Zoom::new(2);
        let parked = FloatingSave {
            geometry: FloatingGeometry {
                width: 0,
                height: 0,
                position: Some(DesktopSpot {
                    x: -32000,
                    y: -32000,
                }),
            },
            zoom,
        };
        let mut saving = Saving::new(SizedBy::User);
        saving.save(moved(), SizedBy::User);
        saving.save(parked, SizedBy::System);
        saving.written();
        assert_eq!(saving.held(), FloatingSave { zoom, ..moved() });
    }

    #[test]
    fn a_window_that_opened_maximized_keeps_the_configs_size_and_place() {
        let zoom = Zoom::new(2);
        let mut saving = Saving::new(SizedBy::System);
        saving.save(FloatingSave { zoom, ..opened() }, SizedBy::System);
        saving.written();
        assert_eq!(
            saving.held(),
            FloatingSave {
                zoom,
                ..configured()
            }
        );
    }

    #[test]
    fn only_windows_sizes_a_minimized_window_and_all_but_macos_a_maximized_one() {
        let system_if = |sized| {
            if sized {
                SizedBy::System
            } else {
                SizedBy::User
            }
        };
        let asks = cfg!(not(target_os = "macos"));
        for (minimized, maximized, sized_by) in [
            (Some(true), false, system_if(cfg!(windows))),
            (Some(false), true, system_if(asks)),
            (None, true, system_if(asks)),
            (Some(false), false, SizedBy::User),
            (None, false, SizedBy::User),
        ] {
            let asked = || {
                assert!(
                    asks,
                    "on macOS winit swaps the window's style mask to answer"
                );
                maximized
            };
            assert_eq!(
                SizedBy::of(minimized, asked),
                sized_by,
                "{minimized:?} {maximized}"
            );
        }
    }

    /// A follow-on failure, as an invalid command buffer after the encoder
    /// error that caused it, never replaces the first, and only the first
    /// stops the window.
    #[test]
    fn a_follow_on_failure_keeps_the_first() {
        let mut stop = Stop::default();
        assert!(stop.fail(anyhow::anyhow!("root cause")), "the first stops");
        assert!(
            !stop.fail(anyhow::anyhow!("follow-on")),
            "a second does not"
        );
        let kept = stop.into_inner().expect("a failure");
        assert_eq!(kept.to_string(), "root cause");
    }
}
