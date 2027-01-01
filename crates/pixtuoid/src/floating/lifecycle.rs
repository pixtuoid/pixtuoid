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
/// next pass: longer than the gaps between a drag's events, so a drag is one
/// write, and short, since a sign-out before it is over loses the change.
const SETTLE: Duration = Duration::from_secs(1);

/// The window as last sent to the config, and when to save it next. The quit's
/// save is not enough: winit has no arm for the `WM_ENDSESSION` a Windows
/// sign-out sends, after which [the session can end any time][end].
///
/// [end]: https://learn.microsoft.com/en-us/windows/win32/shutdown/wm-endsession
#[derive(Debug)]
pub(super) struct SavedWindow {
    /// At first the window as it opened, not as the config has it: opening sends
    /// moves and sizes too, which are not the user's to save.
    sent: FloatingSave,
    due: Option<Instant>,
}

impl SavedWindow {
    pub(super) fn new(opened: FloatingSave) -> Self {
        Self {
            sent: opened,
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

    /// Queue a save of `window` on `saves`, unless it is as last sent and that
    /// save hasn't `failed`.
    pub(super) fn save(
        &mut self,
        window: FloatingSave,
        sized_by: SizedBy,
        failed: bool,
        saves: &Saves,
    ) {
        let window = match sized_by {
            SizedBy::User => window,
            SizedBy::System => FloatingSave {
                geometry: self.sent.geometry,
                ..window
            },
        };
        if window == self.sent && !failed {
            return;
        }
        self.sent = window;
        saves.save(move |path| {
            let save = config::save_floating(path, &window);
            Some(SaveOutcome::of(Setting::Window, save))
        });
    }
}

/// Who gave the window the size and place it has: only the user's are saved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SizedBy {
    User,
    System,
}

impl SizedBy {
    /// The system, for a window that is minimized, which [Windows parks off
    /// every screen][parked], or maximized, which has the screen's size. Where
    /// winit can't tell a minimized one (`None`), the user.
    ///
    /// Never the system on macOS: a minimized window keeps its frame there, and
    /// one its green button enlarged reopens at that size. `maximized` is not
    /// asked, since winit swaps a frameless window's style mask to answer
    /// (winit-0.30.13 `macos/window_delegate.rs:1192-1209`).
    ///
    /// [parked]: https://devblogs.microsoft.com/oldnewthing/20041028-00/?p=37453
    pub(super) fn of(minimized: Option<bool>, maximized: impl FnOnce() -> bool) -> Self {
        if cfg!(not(target_os = "macos")) && (minimized == Some(true) || maximized()) {
            Self::System
        } else {
            Self::User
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
    use crate::panels::ui_state::UiState;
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

    fn opened() -> FloatingSave {
        FloatingSave {
            geometry: FloatingGeometry {
                width: 500,
                height: 310,
                position: Some(DesktopSpot { x: 12, y: 34 }),
            },
            zoom: Zoom::default(),
        }
    }

    fn moved() -> FloatingSave {
        let mut moved = opened();
        moved.geometry.position = Some(DesktopSpot { x: 56, y: 78 });
        moved
    }

    /// A window that opened as [`opened`], over a config of its own.
    struct Saving {
        window: SavedWindow,
        ui: UiState,
        saves: Saves,
        landed: tokio::sync::mpsc::UnboundedReceiver<Landed>,
        path: std::path::PathBuf,
        _dir: tempfile::TempDir,
    }

    impl Saving {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("config.toml");
            let (landing, landed) = tokio::sync::mpsc::unbounded_channel();
            Self {
                window: SavedWindow::new(opened()),
                ui: UiState::new(
                    pixtuoid_scene::theme::ALL_THEMES[0],
                    crate::panels::welcome::WelcomeUi::from_detected(&[]),
                    std::path::PathBuf::from("/tmp/sock"),
                    None,
                    crate::doctor::DriftSeen::default(),
                ),
                saves: Saves::spawn(path.clone(), landing).expect("a save thread"),
                landed,
                path,
                _dir: dir,
            }
        }

        /// Save `window` as the loop does, its outcome landed in the footer;
        /// what the config then holds, `None` where nothing was written.
        fn save(&mut self, window: FloatingSave, sized_by: SizedBy) -> Option<FloatingSave> {
            let failed = self.ui.unsaved[Setting::Window];
            self.window.save(window, sized_by, failed, &self.saves);
            let outcomes = crate::panels::noted::saved(&self.saves, &mut self.landed);
            let written = outcomes.iter().any(|outcome| outcome.written);
            for outcome in outcomes {
                crate::panels::land(&mut self.ui, Landed::Saved(outcome));
            }
            written.then(|| {
                let config = config::load(&self.path, &mut Vec::new());
                let held = config::resolve_floating(&config);
                FloatingSave {
                    geometry: FloatingGeometry {
                        width: held.width,
                        height: held.height,
                        position: held.position,
                    },
                    zoom: held.zoom,
                }
            })
        }

        fn footer(&mut self) -> Option<String> {
            let scene = pixtuoid_core::SceneState::new([0; 10]);
            let now = std::time::SystemTime::now();
            self.ui.build_frames(now, &scene, &[], false).warning
        }
    }

    #[test]
    fn a_change_is_saved_once_the_window_rests() {
        let t0 = Instant::now();
        let mut saved = SavedWindow::new(opened());
        assert!(!saved.rested(t0 + SETTLE), "nothing changed");
        saved.changed(t0);
        let dragged = t0 + SETTLE / 2;
        saved.changed(dragged);
        assert!(!saved.rested(t0 + SETTLE), "it moved half a wait ago");
        assert!(saved.rested(dragged + SETTLE));
        assert!(!saved.rested(dragged + 2 * SETTLE), "told once");
        saved.changed(dragged + 2 * SETTLE);
        assert!(saved.rested(dragged + 3 * SETTLE), "another move");
    }

    /// Opening a window moves and sizes it too, and a quit saves once more.
    #[test]
    fn only_a_changed_window_is_written() {
        let mut saving = Saving::new();
        assert_eq!(saving.save(opened(), SizedBy::User), None);
        assert_eq!(saving.save(moved(), SizedBy::User), Some(moved()));
        assert_eq!(saving.save(moved(), SizedBy::User), None);
    }

    /// Moved back too, which is how the footer's warning of it goes.
    #[test]
    fn a_failed_save_shows_in_the_footer_until_the_next_one_is_written() {
        for next in [moved(), opened()] {
            let mut saving = Saving::new();
            std::fs::write(&saving.path, "not = [valid").unwrap();
            assert_eq!(saving.save(moved(), SizedBy::User), None);
            assert_eq!(
                saving.footer().as_deref(),
                Some("window not saved — reverts at the next launch (see log)")
            );
            std::fs::remove_file(&saving.path).unwrap();
            assert_eq!(saving.save(next, SizedBy::User), Some(next));
            assert_eq!(saving.footer(), None);
        }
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
        let mut saving = Saving::new();
        assert_eq!(saving.save(moved(), SizedBy::User), Some(moved()));
        let zoomed = FloatingSave { zoom, ..moved() };
        assert_eq!(saving.save(parked, SizedBy::System), Some(zoomed));
        assert_eq!(saving.save(parked, SizedBy::System), None);
    }

    #[test]
    fn the_system_sized_a_minimized_or_maximized_window_but_on_macos() {
        let elsewhere = cfg!(not(target_os = "macos"));
        let system = if elsewhere {
            SizedBy::System
        } else {
            SizedBy::User
        };
        for (minimized, maximized, sized_by) in [
            (Some(true), false, system),
            (Some(false), true, system),
            (None, true, system),
            (Some(false), false, SizedBy::User),
            (None, false, SizedBy::User),
        ] {
            let asked = || {
                assert!(elsewhere, "macOS swaps the window's style mask to answer");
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
