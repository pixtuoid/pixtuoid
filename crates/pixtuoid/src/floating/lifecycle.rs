//! What the window loop does around each redraw and at exit, apart from winit
//! and the GPU, so a test drives it with fakes: `FloatingApp` cannot be built
//! without a live event loop.

use super::cadence::{Due, FrameClock};
use crate::jank::Jank;

/// What a redraw touches, from the pass of the loop that asks for it.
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

/// What a pass of the loop does about `due`. Hearing means no redraw is coming
/// for a paint already due, so its due is spent: the one that comes in the end
/// is not late.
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
/// is skipped, skips `record`, the only thing that spends a scheduled
/// redraw's due, so it is spent here.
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
    use pixtuoid_scene::anim::PAINT_FRAME;
    use std::time::{Duration, Instant};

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
            app.jank.due_at(t0);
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
