//! The pixtuoid program: `main.rs` only calls [`run`] and reports its error
//! through [`report_fatal`]. What else is public is for the examples and the
//! integration tests, which are separate crates.

// A print macro panics when its reader leaves (`| head`): CLI and headless
// output goes through a `CliOut`, a stderr notice through a `let _ = writeln!`.
#![cfg_attr(not(test), warn(clippy::print_stdout, clippy::print_stderr))]
// AGENTS.md's org rules, as a lint: no `unwrap()` outside tests.
#![cfg_attr(not(test), warn(clippy::unwrap_used))]

mod app;
pub use app::run;
pub(crate) mod audio;
pub(crate) mod cli;
pub(crate) mod config;
pub(crate) mod doctor;
pub(crate) mod floating;
pub(crate) mod focus;
pub(crate) mod graphics;
pub(crate) mod install;
pub(crate) mod jank;
pub(crate) mod pacing;
pub(crate) mod panels;
pub(crate) mod run_log;
pub(crate) mod runtime;
#[cfg(feature = "serve")]
pub(crate) mod serve;
pub(crate) mod snapshot_flags;
pub(crate) mod sources;
pub(crate) mod term;
pub(crate) mod tui;
pub(crate) mod version;

/// What the examples, the integration tests and the benches reach: each is a
/// separate crate, and this is the only path they have into the lib, so a
/// `pub` item anywhere else that none of them names is one `unreachable_pub`
/// reports. Not an API: it moves with them.
#[doc(hidden)]
pub mod dev {
    #[cfg(target_os = "macos")]
    pub use crate::audio::promote_to_user_initiated;
    pub use crate::cli::desk_cap_parser;
    pub use crate::config::{FLOATING_DEFAULT_H, FLOATING_DEFAULT_W};
    pub use crate::floating::compose::{Change, XrgbSurface, composite, composition};
    pub use crate::floating::geometry::{Zoom, floor_caps_for_buffer, window_geometry};
    pub use crate::floating::offscreen::{OfficeRenderer, Pressing, WindowFrame};
    pub use crate::floating::overlays::{
        OverlayLayers, Overlays, footer_budget, panel_names, panel_preview,
    };
    pub use crate::pacing::{Protocol, cutaway_office, forget_frame, renderer, warm};
    pub use crate::panels::OverlayFrame;
    pub use crate::panels::connection::{
        ConnectionFrame, DaemonRollup, LiveFacet, LiveInfo, SourceOp,
    };
    pub use crate::panels::dashboard::{DashboardFolds, DashboardFrame, build_dashboard_rows};
    pub use crate::panels::ui_state::{
        AppearanceFrame, AppearancePick, RenderFrames, VersionPopupFrame, footer_warning,
        popup_whole,
    };
    pub use crate::panels::welcome::{OnboardingFrame, WelcomeRow, dim_opening};
    pub use crate::panels::widgets::grid_of;
    pub use crate::snapshot_flags::{ClockArgs, named_parser, parse_pair, parse_size, pet_parser};
    pub use crate::sources::{ConnState, ConnectionRow};
    #[cfg(unix)]
    pub use crate::term::{QUERY_TIMEOUT, TTY_READ_CHUNK};
    pub use crate::tui::cutaway::ImageCells;
    pub use crate::tui::frame_clock;
    pub use crate::tui::renderer::{DrawCtx, draw_over_image, draw_scene, scene_buf_size};
    pub use crate::tui::tui_renderer::TuiRenderer;
}

/// Strip control characters (Cc) and bidi controls from an untrusted string
/// before it reaches a terminal: such a value can carry control bytes that
/// reposition the cursor or inject escapes, or reorder the text shown. One
/// chokepoint, so the policy can't drift across its call sites.
pub(crate) fn strip_control_chars(s: &str) -> String {
    s.chars()
        .filter(|c| !pixtuoid_core::source::decoder::is_terminal_unsafe(*c))
        .collect()
}

/// `s` stripped line by line, the lines rejoined with `sep`, so a multi-line
/// message keeps its shape.
pub(crate) fn strip_lines(s: &str, sep: &str) -> String {
    s.lines()
        .map(strip_control_chars)
        .collect::<Vec<_>>()
        .join(sep)
}

/// `s`'s first line, stripped: what a one-line summary holds of a message whose
/// inner cause renders over several lines, as a parser's report does. The cut
/// comes first because [`strip_control_chars`] deletes a newline rather than
/// breaking the line, so stripping first would glue the rest on.
pub(crate) fn strip_first_line(s: &str) -> String {
    strip_control_chars(s.lines().next().unwrap_or_default())
}

/// A path as a terminal shows it, stripped. A path from config, env or a
/// hand-editable hook command is stripped where it enters the text that
/// quotes it; per-output-site stripping already missed the `doctor` stdout
/// path once.
pub(crate) fn display_path(p: &std::path::Path) -> String {
    strip_control_chars(&p.display().to_string())
}

/// A CLI command's stdout. A reader that leaves early (`| head`) is not a
/// failure: a write into a broken pipe succeeds, marks the stream
/// [`closed`](Self::closed) and drops every later write, so the command still
/// completes its side effects and exits with its own verdict, where `println!`
/// would panic. Any other write error still fails.
#[derive(Debug)]
pub(crate) struct CliOut<W> {
    inner: W,
    closed: bool,
}

impl<W: std::io::Write> CliOut<W> {
    /// `inner`, with a broken pipe treated as the reader leaving.
    pub(crate) fn new(inner: W) -> Self {
        Self {
            inner,
            closed: false,
        }
    }

    /// Whether the reader has gone away.
    pub(crate) fn closed(&self) -> bool {
        self.closed
    }

    fn absorb_broken_pipe<T>(
        &mut self,
        result: std::io::Result<T>,
        on_close: T,
    ) -> std::io::Result<T> {
        match result {
            Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => {
                self.closed = true;
                Ok(on_close)
            }
            other => other,
        }
    }
}

impl<W: std::io::Write> std::io::Write for CliOut<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.closed {
            return Ok(buf.len());
        }
        let result = self.inner.write(buf);
        self.absorb_broken_pipe(result, buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        if self.closed {
            return Ok(());
        }
        let result = self.inner.flush();
        self.absorb_broken_pipe(result, ())
    }
}

/// Stdout for a CLI command's output; see [`CliOut`].
pub(crate) fn cli_stdout() -> CliOut<std::io::Stdout> {
    CliOut::new(std::io::stdout())
}

/// A fatal error's chain as `main` returning `Err` would print it, stripped line
/// by line so the chain keeps its shape.
fn fatal_error_text(e: &anyhow::Error) -> String {
    format!("Error: {}", strip_lines(&format!("{e:?}"), "\n"))
}

/// Write `e`'s [report](fatal_error_text) to stderr, [within](within)
/// [`EXIT_WAIT`]: a failed run must still end with stderr into a paused pipe,
/// where a quit signal no longer kills it once a run has armed its own (tokio
/// never unregisters a signal handler:
/// <https://docs.rs/tokio/1.54.1/tokio/signal/unix/fn.signal.html>).
/// Mechanism for `main`, not contract.
#[doc(hidden)]
pub fn report_fatal(e: &anyhow::Error) {
    let write = |report: &str| {
        use std::io::Write as _;
        // Not `eprintln!`, which panics when the write fails (a broken pipe): a
        // clean failure must not turn into a crash.
        let _ = writeln!(std::io::stderr(), "{report}");
    };
    let report = fatal_error_text(e);
    let bounded = report.clone();
    if !within("fatal-report", EXIT_WAIT, move || write(&bounded)) {
        // No thread to bound it, as when the run failed for want of one: an
        // unbounded report beats none.
        write(&report);
    }
}

/// How long an exit gives each piece of its outside work before it goes on
/// without it: a stalled sink would hold it for good, and a sink that keeps up
/// needs far less, so the exit outranks what is left.
pub(crate) const EXIT_WAIT: std::time::Duration = std::time::Duration::from_secs(1);

/// Run `work` on a thread of its own named `name`, and wait for it at most
/// `bound`, since a thread's [join](std::thread::JoinHandle::join) takes no
/// timeout: outside work (a write to a reader, a device's close) can block for
/// good, and the caller goes on either way. A
/// thread still stuck finishes detached, or dies with the process. Returns
/// whether the thread started; when it did not, `work` was dropped unrun.
pub(crate) fn within(
    name: &str,
    bound: std::time::Duration,
    work: impl FnOnce() + Send + 'static,
) -> bool {
    let (done, finished) = std::sync::mpsc::channel();
    // `Builder::spawn`: running out of threads is then an `Err` the caller
    // answers (`report_fatal` writes inline), where `thread::spawn` panics
    // (https://doc.rust-lang.org/1.100.0/std/thread/struct.Builder.html#method.spawn).
    let started = std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            work();
            let _ = done.send(());
        })
        .is_ok();
    // A spawn that fails drops `done`, which ends the wait at once.
    let _ = finished.recv_timeout(bound);
    started
}

/// The one URL launcher: `open::that` blocks on Linux until the
/// browser exits (`xdg-open`), freezing frames, input and the quit arm on the event
/// loop. A failed launch only logs: the click does nothing on screen.
pub(crate) fn open_url(url: &str) {
    if let Err(e) = open::that_detached(url) {
        tracing::warn!(error = %e, url = ?url, "opening a url failed");
    }
}

/// Test-only `tracing` capture for asserting on what reaches the log sink.
#[cfg(test)]
pub(crate) mod test_capture {
    use std::io::Write;
    use std::sync::{Arc, Mutex};
    use tracing_subscriber::fmt::MakeWriter;

    #[derive(Clone, Default)]
    pub(crate) struct Buf(Arc<Mutex<Vec<u8>>>);
    impl Buf {
        /// Everything written so far.
        pub(crate) fn text(&self) -> String {
            String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
        }
    }
    impl Write for Buf {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    impl MakeWriter<'_> for Buf {
        type Writer = Buf;
        fn make_writer(&self) -> Buf {
            self.clone()
        }
    }

    /// Capture in the line format the bin's `logging::init` writes to its log
    /// file (no ANSI), so an assertion is validated against the REAL format, not
    /// an assumed one.
    pub(crate) fn capture(f: impl FnOnce()) -> String {
        capture_with(crate::app::logging::fmt_layer().with_ansi(false), f)
    }

    /// What `layer` writes of what `f` logs.
    pub(crate) fn capture_with<N, E>(
        layer: tracing_subscriber::fmt::Layer<tracing_subscriber::Registry, N, E>,
        f: impl FnOnce(),
    ) -> String
    where
        N: for<'w> tracing_subscriber::fmt::FormatFields<'w> + Send + Sync + 'static,
        E: tracing_subscriber::fmt::FormatEvent<tracing_subscriber::Registry, N>
            + Send
            + Sync
            + 'static,
    {
        use tracing_subscriber::layer::SubscriberExt;
        let buf = Buf::default();
        let sub = tracing_subscriber::registry().with(layer.with_writer(buf.clone()));
        tracing::subscriber::with_default(sub, f);
        buf.text()
    }
}

#[cfg(test)]
pub(crate) mod test_io {
    /// Fails ONE write, the `fail_at`th (0-based), with `kind`, and accepts
    /// every other: a stream that recovers is what shows a caller stopped
    /// writing rather than kept hitting the error.
    pub(crate) struct FailOnce {
        pub(crate) fail_at: usize,
        pub(crate) kind: std::io::ErrorKind,
        pub(crate) calls: usize,
        pub(crate) written: Vec<u8>,
    }

    impl FailOnce {
        pub(crate) fn new(fail_at: usize, kind: std::io::ErrorKind) -> Self {
            Self {
                fail_at,
                kind,
                calls: 0,
                written: Vec::new(),
            }
        }
    }

    impl std::io::Write for FailOnce {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.calls += 1;
            if self.calls - 1 == self.fail_at {
                return Err(self.kind.into());
            }
            self.written.extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// The text of the repo file at `path`, which a test pins to the code.
    pub(crate) fn repo_file(path: &str) -> String {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        std::fs::read_to_string(root.join(path))
            .unwrap_or_else(|e| panic!("{path} moved or was renamed: {e}"))
    }

    /// [`repo_file`]'s text with each run of whitespace one space, so a pinned
    /// phrase holds wherever the prose wraps.
    pub(crate) fn repo_prose(path: &str) -> String {
        repo_file(path)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// The `### heading` section of [`repo_prose`]'s `prose`, up to the next
    /// heading.
    pub(crate) fn doc_section<'a>(prose: &'a str, heading: &str) -> &'a str {
        prose
            .split_once(&format!("### {heading} "))
            .and_then(|(_, rest)| rest.split(" ##").next())
            .unwrap_or_else(|| panic!("no {heading:?} section: renamed or removed"))
    }
}

/// What every painter's photosensitive tests drive and measure: a strike,
/// the frames it is drawn on, and what reached the screen.
#[cfg(test)]
pub(crate) mod test_flash {
    use std::sync::{Arc, OnceLock};
    use std::time::{Duration, SystemTime};

    use pixtuoid_core::state::{MAX_FLOORS, SceneState};
    use pixtuoid_scene::anim::{FULL_TICK_MS, Motion, PHOTOSENSITIVE_PHASE_MIN_MS};
    use pixtuoid_scene::floor::{Conditions, FloorInputs, FloorSession, PetInputs};
    use pixtuoid_scene::look::{Look, RenderInputs};
    use pixtuoid_scene::pack::OfficeArt;
    use pixtuoid_scene::screen::Flashes;
    use pixtuoid_scene::sky::{Weather, WeatherPolicy};

    /// How long a probe looks for a flash before the test gives up on it.
    const MINUTE_MS: u64 = 60_000;

    /// The bundled pack, parsed once per test process.
    pub(crate) fn pack() -> &'static OfficeArt {
        pack_static()
    }

    /// [`pack`], shared.
    pub(crate) fn pack_arc() -> Arc<OfficeArt> {
        Arc::clone(pack_static())
    }

    fn pack_static() -> &'static Arc<OfficeArt> {
        static PACK: OnceLock<Arc<OfficeArt>> = OnceLock::new();
        PACK.get_or_init(|| {
            Arc::new(pixtuoid_scene::pack::load_bundled_pack().expect("bundled pack"))
        })
    }

    /// What an empty floor's frame flashes at `at`, rendered on `session` as a
    /// painter renders it.
    fn rendered_flash(
        session: &mut FloorSession,
        conditions: Conditions,
        at: SystemTime,
    ) -> Flashes {
        let scene = SceneState::new([8; MAX_FLOORS]);
        session.render(
            Look::HALF_BLOCKS,
            RenderInputs {
                world: FloorInputs {
                    scene: &scene,
                    now: at,
                    conditions,
                    pets: PetInputs::default(),
                },
                theme: pixtuoid_scene::theme::ALL_THEMES[0],
                viewport: pixtuoid_scene::layout::min_layout_size().into(),
                gateway: None,
                debug_walkable: false,
                dim: pixtuoid_scene::look::Dim::NONE,
            },
        );
        session
            .picture()
            .map(|picture| picture.flashes)
            .unwrap_or_default()
    }

    /// A forced storm's first strike after local noon, on a Full floor.
    pub(crate) struct Strike {
        pub(crate) weather: WeatherPolicy,
        pub(crate) start: SystemTime,
        pub(crate) end: SystemTime,
        /// Where its phase changes, its start and its return to dark included.
        pub(crate) changes: Vec<SystemTime>,
    }

    pub(crate) fn storm_strike() -> Strike {
        let ms = Duration::from_millis;
        let weather = WeatherPolicy::Forced(Weather::Storm);
        let conditions = Conditions::default()
            .with_weather(weather)
            .with_motion(Motion::Full);
        // A fresh floor each instant: a room never left to dim, so only the sky flashes.
        let phase = |at| rendered_flash(&mut FloorSession::new(pack_arc()), conditions, at);
        let noon = pixtuoid_scene::localclock::at_hour_min(12, 0);
        let start = pixtuoid_scene::sky::first_strike_after(noon, conditions.motion)
            .expect("a Full sky strikes");
        let dark = phase(start - ms(FULL_TICK_MS));
        let (mut was, mut changes) = (phase(start), vec![start]);
        assert!(
            dark == Flashes::default() && was != Flashes::default(),
            "the painted strike opens where the sky's search places it"
        );
        // The flash reads only the floor's beat (`both_painters_paint_one_frame_per_beat`).
        let end = (1..MINUTE_MS / FULL_TICK_MS)
            .map(|n| start + ms(n * FULL_TICK_MS))
            .find(|&at| {
                let now = phase(at);
                if now != was {
                    changes.push(at);
                    was = now;
                }
                now == Flashes::default()
            })
            .expect("a strike ends within a minute");
        Strike {
            weather,
            start,
            end,
            changes,
        }
    }

    /// How late each painter's slow twin lands its frame: one value, so the
    /// half-block, cutaway and floating twins test one model.
    pub(crate) const SLOW: Duration = Duration::from_millis(60);

    /// Four frames over `strike`: one long in the dark; one late in its first
    /// phase; one at its second phase's start, inside the floor of the last,
    /// so held; and the first the floor after the last, so shown.
    pub(crate) fn held_frames(strike: &Strike) -> [SystemTime; 4] {
        let floor = Duration::from_millis(PHOTOSENSITIVE_PHASE_MIN_MS);
        let second = strike.changes[1];
        let late = second - floor / 4;
        [strike.start - 2 * floor, late, second, late + floor]
    }

    /// A starved neon's first burst of catches on an empty, clear, Full floor:
    /// a painter's two setup frames empty the room and land the tube, and the
    /// burst follows a second later.
    pub(crate) struct Stutter {
        pub(crate) weather: WeatherPolicy,
        pub(crate) setup: [SystemTime; 2],
        pub(crate) start: SystemTime,
        pub(crate) end: SystemTime,
        /// Where its catches and darks begin, the last return to dark included.
        pub(crate) changes: Vec<SystemTime>,
    }

    pub(crate) fn starved_stutter() -> Stutter {
        use pixtuoid_scene::floor::VacancyDim;
        const BURST_MS: u64 = 1_000;
        let ms = Duration::from_millis;
        let weather = WeatherPolicy::Forced(Weather::Clear);
        let conditions = Conditions::default()
            .with_weather(weather)
            .with_motion(Motion::Full);
        let noon = pixtuoid_scene::localclock::at_hour_min(12, 0);
        let setup = [noon, noon + ms(VacancyDim::VACANCY_DEBOUNCE_MS)];
        let mut session = FloorSession::new(pack_arc());
        let mut phase = |at| rendered_flash(&mut session, conditions, at);
        phase(setup[0]);
        let mut was = phase(setup[1]);
        let mut last = setup[1];
        let mut changed: Vec<SystemTime> = Vec::new();
        for at in (1..=MINUTE_MS / FULL_TICK_MS).map(|n| setup[1] + ms(n * FULL_TICK_MS)) {
            let now = phase(at);
            if now != was {
                // A burst opens after a second of dark, so none is caught mid-way.
                let opens = at.duration_since(last).expect("in order") >= ms(BURST_MS);
                if !changed.is_empty() || opens {
                    changed.push(at);
                }
                (was, last) = (now, at);
            }
            if changed
                .first()
                .is_some_and(|&first| at > first + ms(BURST_MS))
            {
                break;
            }
        }
        let start = *changed
            .first()
            .expect("a starved tube catches within a minute");
        changed.retain(|&at| at <= start + ms(BURST_MS));
        Stutter {
            weather,
            setup,
            start,
            end: *changed.last().expect("a burst"),
            changes: changed,
        }
    }

    /// Whether a logical unit is the neon sign's tube on its west side or the
    /// wall it lights, in a viewport no chrome covers: what a starved tube's
    /// catch changes and nothing else in an empty office does.
    pub(crate) fn neon_tube() -> impl Fn(u16, u16) -> bool {
        let board = pixtuoid_scene::layout::SceneLayout::compute(
            pixtuoid_scene::layout::min_layout_size().into(),
            None,
            0,
        )
        .expect("the minimum lays out")
        .board();
        move |x, y| x < board.x && y < board.y + board.height
    }

    /// The frame periods and first-frame offsets a painter whose frames come
    /// each `tick` is driven at: each tick or half again as long, landing on
    /// a phase's start or half a frame after.
    pub(crate) fn frame_grid(tick: Duration) -> impl Iterator<Item = (Duration, Duration)> {
        [tick, tick * 3 / 2]
            .into_iter()
            .flat_map(|frame| [(frame, Duration::ZERO), (frame, frame / 2)])
    }

    /// The instants a painter's frames land after `from`, each `frame` on,
    /// through the first at or past `until`. Each is `from` plus a multiple,
    /// never a running sum, so a clock coarser than `frame` (Windows'
    /// `SystemTime` counts 100 ns) truncates it once rather than drifting.
    pub(crate) fn frames_after(
        from: SystemTime,
        frame: Duration,
        until: SystemTime,
    ) -> impl Iterator<Item = SystemTime> {
        let span = until.duration_since(from).unwrap_or_default();
        let n = u32::try_from(span.as_nanos().div_ceil(frame.as_nanos())).unwrap_or(u32::MAX);
        (1..=n).map(move |k| from + frame * k)
    }

    /// How far before a phase a painter's frames start, on its frame grid:
    /// the dark before has shown the floor, as the gap between strikes sees
    /// to.
    pub(crate) fn lead(frame: Duration) -> Duration {
        let floor = Duration::from_millis(PHOTOSENSITIVE_PHASE_MIN_MS);
        frame * (floor.as_nanos().div_ceil(frame.as_nanos()) as u32 + 1)
    }

    /// `changed`, the instants a picture's flash changed on screen, are
    /// `changes` of them, and each phase between showed at least the floor.
    pub(crate) fn assert_each_phase_holds_the_floor(
        changed: &[SystemTime],
        changes: usize,
        at: &str,
    ) {
        assert_eq!(changed.len(), changes, "{at}: {changed:?}");
        for pair in changed.windows(2) {
            let shown = pair[1].duration_since(pair[0]).expect("in order");
            assert!(
                shown >= Duration::from_millis(PHOTOSENSITIVE_PHASE_MIN_MS),
                "{at}: a phase shown {shown:?}"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_io::FailOnce;

    #[test]
    fn a_broken_pipe_closes_the_stream_and_drops_later_writes() {
        use std::io::Write;
        let mut out = CliOut::new(FailOnce::new(1, std::io::ErrorKind::BrokenPipe));
        writeln!(out, "first").expect("written");
        assert!(!out.closed());
        writeln!(out, "second").expect("a broken pipe is not an error");
        assert!(out.closed());
        writeln!(out, "third").expect("dropped");
        assert_eq!(out.inner.written, b"first\n");
    }

    #[test]
    fn any_other_write_error_still_fails() {
        use std::io::Write;
        let mut out = CliOut::new(FailOnce::new(0, std::io::ErrorKind::StorageFull));
        assert!(writeln!(out, "x").is_err());
        assert!(!out.closed());
    }

    #[test]
    fn display_path_strips_control_chars_from_a_hostile_path() {
        let hostile = std::path::Path::new("/x/\x1b]0;pwned\x07\x1b[31mhook");
        let got = display_path(hostile);
        assert!(!got.chars().any(|c| c.is_control()), "{got:?}");
        assert!(got.contains("hook") && got.contains("/x/"), "{got:?}");
    }

    #[test]
    fn a_fatal_error_keeps_its_chain_and_loses_its_controls() {
        let e = anyhow::anyhow!("bad key \u{1b}[31m\u{202e}")
            .context("failed to load sprite pack from \"/p\"");
        let text = fatal_error_text(&e);
        assert!(
            !text.contains('\u{1b}') && !text.contains('\u{202e}'),
            "{text:?}"
        );
        assert!(
            text.starts_with("Error: failed to load sprite pack"),
            "{text:?}"
        );
        assert!(text.contains("\nCaused by:\n"), "{text:?}");
    }

    #[test]
    fn strips_c0_and_c1_controls() {
        assert_eq!(strip_control_chars("a\x1b[31mb\x07c"), "a[31mbc");
        assert_eq!(strip_control_chars("x\u{0085}y"), "xy"); // C1 NEL
    }

    #[test]
    fn strips_trojan_source_bidi_controls() {
        assert_eq!(strip_control_chars("safe\u{202E}gpj.exe"), "safegpj.exe");
        for c in [
            '\u{061C}', '\u{200E}', '\u{200F}', '\u{202A}', '\u{202B}', '\u{202C}', '\u{202D}',
            '\u{202E}', '\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}',
        ] {
            assert_eq!(
                strip_control_chars(&format!("a{c}b")),
                "ab",
                "U+{:04X} not stripped",
                c as u32
            );
        }
    }

    #[test]
    fn keeps_ordinary_text_and_non_bidi_unicode() {
        let s = "hello wörld café 日本語 🦞";
        assert_eq!(strip_control_chars(s), s);
    }

    #[test]
    fn a_first_line_drops_the_rest_instead_of_gluing_it_on() {
        let report = "parse error at line 1, column 7\n  |\n1 | not = =\n  |       ^";
        assert_eq!(strip_first_line(report), "parse error at line 1, column 7");
        // What stripping before the cut would leave in its place.
        assert_eq!(
            strip_control_chars(report),
            "parse error at line 1, column 7  |1 | not = =  |       ^"
        );
        assert_eq!(strip_first_line("one line\u{202e}"), "one line");
        assert_eq!(strip_first_line(""), "");
    }
}
