//! Runtime wiring: `RunConfig` (the startup inputs), how a command that arms its
//! quit signals starts and ends its runtime ([`on_runtime`]), the boot-capacity math,
//! and the headless summary formatter. The async glue lives in `driver.rs`, over the
//! tasks `pipeline.rs` spawns.

pub(crate) mod driver;
pub(crate) mod gate;
pub(crate) mod pipeline;
pub(crate) mod today;

pub(crate) use driver::run;
pub(crate) use pixtuoid_core::source::hook::ConnectedSources;

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use pixtuoid_core::SceneState;
use pixtuoid_core::source::manager::SourceDeath;
use pixtuoid_core::state::{ActivityState, CalledTool, DaemonState, MAX_FLOORS, ToolUse};
use ratatui::layout::Size as TermSize;
use tokio::sync::{Notify, mpsc, watch};

use crate::graphics::Plan;

/// The scene feed of a painter (TUI, floating) or `serve`:
/// [`SceneSink::Latest`](pipeline::SceneSink) publishes a fresh `Arc<SceneState>`
/// after each change. A reader clones the `Arc` out of `borrow()` before it uses
/// the scene: a held borrow [blocks the writer](watch::Receiver::borrow).
pub(crate) type SceneRx = watch::Receiver<Arc<SceneState>>;

/// Fallback desk capacity when the terminal cannot be queried (e.g. headless mode).
pub(crate) const FALLBACK_DESKS: usize = 16;

/// Run `body` on a new multi-thread runtime, then end it, waiting at most
/// [`EXIT_WAIT`](crate::EXIT_WAIT) for its blocking work, which its drop would wait
/// for without end (<https://docs.rs/tokio/1.54.1/tokio/runtime/struct.Runtime.html#shutdown>):
/// a read a stalled disk holds must not hold a quit whose signal the run's own
/// handler now takes.
///
/// # Errors
///
/// If the runtime cannot be built.
pub(crate) fn on_runtime<T>(body: impl FnOnce(&tokio::runtime::Runtime) -> T) -> anyhow::Result<T> {
    use anyhow::Context as _;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("building the tokio runtime")?;
    let done = body(&runtime);
    runtime.shutdown_timeout(crate::EXIT_WAIT);
    Ok(done)
}

/// The startup inputs `build_run_config` resolves once for `run`, `floating` and
/// `serve`. The `theme` is already resolved (`config::resolve_theme` validates the CLI
/// and the config in one place), so an unknown theme can't reach the runtime by construction.
#[derive(Debug)]
pub(crate) struct RunConfig {
    pub(crate) socket: Option<PathBuf>,
    pub(crate) desk_cap: Option<usize>,
    pub(crate) headless: bool,
    pub(crate) config_path: PathBuf,
    pub(crate) theme: &'static pixtuoid_scene::theme::Theme,
    pub(crate) pets: Vec<pixtuoid_scene::pet::Pet>,
    /// The resolved set of CONNECTED source ids (registry names). A disconnected
    /// source's events are dropped + its sprites evicted.
    pub(crate) connected: HashSet<String>,
    /// Where the warn-floor log lives, which the Sources panel reads for each
    /// source's drift history.
    pub(crate) log: crate::run_log::LogLocation,
    /// The sources this run's decode drift has named, for the footer nudge.
    pub(crate) drift: crate::doctor::DriftSeen,
    /// Nothing is connected over a config that loaded (`sources::is_first_run`) —
    /// the onboarding "move-in" overlay may open (`UiState::boot`). Ignored by headless.
    pub(crate) first_run: bool,
    /// Resolved `[audio]` settings — muted defaults TRUE (the lazy spawn waits for the
    /// first [`keys::MUTE`](crate::panels::keys::MUTE)), volume pre-clamped by
    /// `config::resolve_audio`. Headless ignores it.
    pub(crate) audio: crate::config::AudioConfig,
    /// Resolved by `config::resolve`. Headless and `floating` ignore it.
    pub(crate) look: crate::graphics::LookChoice,
    /// Resolved by `config::resolve_motion`; `auto` is what the TUI's graphics
    /// plan affords, and Full in the floating window.
    pub(crate) motion: crate::config::MotionMode,
    /// `[floating]` from the run's one config load; only `floating` reads it.
    pub(crate) floating: crate::config::FloatingConfig,
}

/// Each floor's desks in the fewest that any of `offices` holds, each floor
/// with its own seed; 0 where a floor's layout rejects one, or there is none.
pub(crate) fn floor_capacities(
    offices: &enum_map::EnumMap<
        pixtuoid_scene::look::LookKind,
        Option<pixtuoid_scene::layout::Size>,
    >,
) -> [usize; MAX_FLOORS] {
    std::array::from_fn(|i| {
        // The ONE seed derivation every call site shares — an inline copy of the
        // formula would silently drift the published capacities from the rendered
        // layout, seating agents at desks it lacks.
        let seed = pixtuoid_scene::floor::floor_seed(i);
        offices
            .values()
            .flatten()
            .map(|&office| {
                pixtuoid_scene::floor::floor_capacity(
                    pixtuoid_scene::layout::Viewport::from(office),
                    seed,
                )
            })
            .min()
            .unwrap_or_default()
    })
}

/// [`floor_capacities`] of `term` as the boot seed: what the first frame will
/// publish, so the boot race seats no one that frame moves.
pub(crate) fn boot_capacities_for(plan: Plan, term: TermSize) -> [usize; MAX_FLOORS] {
    floor_capacities(&plan.seat_extents(term))
}

/// Clamp each floor's capacity to an optional `--max-desks` cap: the one clamp
/// the boot seed and every frame's publish share, so the first frame re-seats no
/// one the boot seated.
pub(crate) fn cap_capacities(base: [usize; MAX_FLOORS], cap: Option<usize>) -> [usize; MAX_FLOORS] {
    match cap {
        Some(c) => base.map(|x| x.min(c)),
        None => base,
    }
}

/// The headless-vs-interactive boot capacity POLICY: headless (no `plan`) honors
/// `--max-desks` UNCLAMPED and never calls `measure`; interactive clamps
/// [`boot_capacities_for`] to the cap ([`cap_capacities`]).
pub(crate) fn resolve_boot_caps(
    desk_cap: Option<usize>,
    plan: Option<Plan>,
    measure: impl FnOnce() -> TermSize,
) -> [usize; MAX_FLOORS] {
    match (desk_cap, plan) {
        (Some(cap), None) => [cap; MAX_FLOORS],
        (None, None) => [FALLBACK_DESKS; MAX_FLOORS],
        (cap, Some(plan)) => cap_capacities(boot_capacities_for(plan, measure()), cap),
    }
}

// The headless stdout summary derives labels / tool detail / Notification reason
// from untrusted transcript+hook input, so a crafted ANSI/OSC escape would otherwise
// reach the user's terminal verbatim (the TUI is immune — ratatui neutralizes escapes
// in its cell buffer).
use crate::strip_control_chars as sanitize_line;
use pixtuoid_scene::display::text::one_line;
use pixtuoid_scene::footer::activity;
use pixtuoid_scene::nameplate::Namesakes;

fn summarize(scene: &SceneState) -> String {
    // One line lists every floor, so namesakes on two floors must read apart too.
    let namesakes = Namesakes::of(scene.agents.values());
    let agents: Vec<String> = scene
        .agents
        .values()
        .map(|a| {
            let state = match activity(a) {
                None => "exiting".to_string(),
                Some(ActivityState::Idle) => "idle".to_string(),
                Some(ActivityState::Running {
                    item:
                        Some(ToolUse {
                            tool: CalledTool::Detail(detail),
                            ..
                        }),
                }) => {
                    format!("running({})", sanitize_line(&one_line(&detail.display())))
                }
                Some(ActivityState::Running { .. }) => "running".to_string(),
                Some(ActivityState::RequiresAction {
                    reason: Some(reason),
                }) => {
                    format!("requires_action({})", sanitize_line(&one_line(reason)))
                }
                Some(ActivityState::RequiresAction { reason: None }) => {
                    "requires_action".to_string()
                }
            };
            let desk = a.desk.map_or_else(
                || "-".to_owned(),
                // Counted across the whole office, so no two floors' desks print alike.
                |desk| {
                    let below: usize = scene.floor_capacities().iter().take(desk.floor).sum();
                    (below + desk.index.0).to_string()
                },
            );
            format!(
                "{}@{desk}:{state}",
                sanitize_line(&namesakes.nameplate(a).to_string())
            )
        })
        .collect();
    // Daemon-style sources (the OpenClaw gateway lobster) render as wandering mascots,
    // not desk agents — surface them here too so headless is a complete window onto the
    // scene. The source name is a registry id (controlled), but sanitize it like every
    // other field on this stdout path.
    let daemons: Vec<String> = scene
        .daemons()
        .map(|(source, instance, p)| {
            let state = match p.display_state() {
                DaemonState::Idle => "idle",
                DaemonState::Running => "running",
                DaemonState::Degraded => "degraded",
                DaemonState::Down => "down",
            };
            // The instance (an OpenClaw gateway port) is load-bearing, not cosmetic:
            // two gateways are two rows, so the live-e2e can assert one going down
            // leaves the other alone.
            format!(
                "{}@{}:{}",
                sanitize_line(source),
                sanitize_line(instance.as_str()),
                state
            )
        })
        .collect();
    format!(
        "agents=[{}] daemons=[{}]",
        agents.join(", "),
        daemons.join(", ")
    )
}

/// Headless stdout: one [`summarize`] line per change of the scene. It follows
/// every applied event, never a sample, so a state that lasts no frame (a call
/// that starts and ends in one transcript read) is still logged.
#[derive(Default)]
pub(crate) struct TransitionLog {
    last: String,
}

impl TransitionLog {
    /// `scene`'s line, when it differs from the last one logged.
    pub(crate) fn line(&mut self, scene: &SceneState) -> Option<String> {
        let line = summarize(scene);
        (line != self.last).then(|| {
            self.last.clone_from(&line);
            line
        })
    }
}

/// How many lines headless stdout may fall behind before its reader counts as
/// stalled and the run ends: far past a live burst (a long transcript's first
/// sight replays every call), and at about a hundred bytes a line, a few MB.
pub(crate) const TRANSITION_LOG_CAPACITY: usize = 1 << 16;

/// Headless stdout's bounded queue. Its producers (the reducer's transitions,
/// headless's death lines) never block: a line that finds it full flags a
/// stall, which ends the run, since dropping or merging lines would leave the
/// log silently incomplete.
#[derive(Clone)]
pub(crate) struct LogQueue {
    lines: mpsc::Sender<String>,
    stall: Arc<Stall>,
}

#[derive(Default)]
struct Stall {
    flagged: Notify,
    refused: AtomicUsize,
}

impl LogQueue {
    /// A queue of `capacity` lines, and the receiver its reader drains.
    pub(crate) fn bounded(capacity: usize) -> (Self, mpsc::Receiver<String>) {
        let (lines, rx) = mpsc::channel(capacity);
        (
            Self {
                lines,
                stall: Arc::default(),
            },
            rx,
        )
    }

    /// Queue `line`; `false` once the reader has left or stalled.
    pub(crate) fn push(&self, line: String) -> bool {
        match self.lines.try_send(line) {
            Ok(()) => true,
            Err(mpsc::error::TrySendError::Full(_)) => {
                self.stall.refused.fetch_add(1, Ordering::Relaxed);
                self.stall.flagged.notify_one();
                false
            }
            Err(mpsc::error::TrySendError::Closed(_)) => false,
        }
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.lines.is_closed()
    }

    /// Resolves once a push found the queue full.
    pub(crate) async fn stalled(&self) {
        self.stall.flagged.notified().await;
    }

    /// Lines a stalled reader leaves unwritten: those queued, and those refused.
    pub(crate) fn unwritten(&self) -> usize {
        self.lines.max_capacity() - self.lines.capacity()
            + self.stall.refused.load(Ordering::Relaxed)
    }
}

/// Format a `SourceDeath` for the death line headless and serve print. Both fields are
/// `sanitize_line`d before printing: `error` is `format!("{e:#}")` of an `anyhow` chain
/// that can embed external strings carrying terminal escapes, and `source` is sanitized
/// too for defense-in-depth.
pub(crate) fn format_source_death(d: &SourceDeath) -> String {
    format!(
        "warning: source '{}' died: {}",
        sanitize_line(&d.source),
        sanitize_line(&d.error)
    )
}

/// The not-yet-surfaced tail of the grow-only `SourceDeath` watch, advancing
/// `seen` past it. Each consumer surfaces a death exactly once by tracking a running
/// count — logging the whole borrow on every change would re-warn all prior deaths,
/// reading as repeated crashes in forensics.
pub(crate) fn unseen_deaths<'a>(deaths: &'a [SourceDeath], seen: &mut usize) -> &'a [SourceDeath] {
    let unseen = &deaths[*seen..];
    *seen = deaths.len();
    unseen
}

/// A boxed quit arm.
type QuitArm = std::pin::Pin<Box<dyn std::future::Future<Output = QuitSignal> + Send>>;

/// The signals that mean quit, one list. SIGHUP is the terminal window closing.
#[cfg(unix)]
const QUIT_SIGNALS: [(tokio::signal::unix::SignalKind, &str); 4] = {
    use tokio::signal::unix::SignalKind;
    [
        (SignalKind::interrupt(), "SIGINT"),
        (SignalKind::terminate(), "SIGTERM"),
        (SignalKind::hangup(), "SIGHUP"),
        (SignalKind::quit(), "SIGQUIT"),
    ]
};

/// The quit signal that ended a run. After the painter's teardown,
/// [`reraise`](Self::reraise) hands it back to the kernel, so the exit status and a
/// SIGQUIT core dump are its own
/// (<https://sourceware.org/glibc/manual/2.44/html_node/Termination-in-Handler.html>,
/// <https://sourceware.org/glibc/manual/2.44/html_node/Termination-Signals.html#index-SIGQUIT>);
/// for SIGINT a waiting shell reads the death as the user's interrupt
/// (<https://www.cons.org/cracauer/sigint.html>).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct QuitSignal(#[cfg(unix)] std::os::raw::c_int);

impl QuitSignal {
    #[cfg(test)]
    pub(crate) fn test() -> Self {
        #[cfg(unix)]
        return Self(libc::SIGTERM);
        #[cfg(not(unix))]
        Self()
    }

    /// Deliver the signal again under its default disposition. Returns only
    /// where the platform has no such signal.
    pub(crate) fn reraise(self) {
        #[cfg(unix)]
        // SAFETY: resetting a disposition and raising the signal that already
        // ran this process's handler.
        unsafe {
            libc::signal(self.0, libc::SIG_DFL);
            libc::raise(self.0);
        }
    }
}

/// The platform's quit signals (`QUIT_SIGNALS`; `windows_arms` on Windows), their
/// handlers installed as they are built: armed before a painter sets up what its exit
/// undoes (the TUI's terminal modes, the floating window's saved geometry, the
/// kitty shared-memory unlink), so no signal can land in between and kill the
/// process by its default disposition. A signal inherited as SIG_IGN stays
/// unarmed: a handler would replace the ignore that `nohup`
/// (<https://pubs.opengroup.org/onlinepubs/9799919799/utilities/nohup.html#tag_20_89_03>), or a
/// non-job-control shell for a background job
/// (<https://pubs.opengroup.org/onlinepubs/9799919799/utilities/V3_chap02.html#tag_19_12>), gave a run
/// meant to outlive its terminal.
pub(crate) struct QuitArms(Vec<QuitArm>);

/// Set by the first [`QuitArms::arm`]: a run that handles its own quit tears
/// down before the process ends, so no other listener may end it first.
#[cfg(unix)]
static QUIT_OWNED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

impl QuitArms {
    /// The arms of a run that owns its quit: its caller re-raises the signal
    /// once its teardown is done.
    pub(crate) fn arm() -> Self {
        #[cfg(unix)]
        QUIT_OWNED.store(true, Ordering::SeqCst);
        Self::listener()
    }

    /// [`Self::arm`]'s handlers, for a listener that leaves ending the process
    /// to a run that armed its own.
    pub(crate) fn listener() -> Self {
        #[cfg(unix)]
        let arms = QUIT_SIGNALS.into_iter().filter_map(arm_signal).collect();
        #[cfg(not(unix))]
        let arms = windows_arms();
        Self(arms)
    }

    /// Whether a run [armed](Self::arm) to own its quit.
    #[cfg(unix)]
    pub(crate) fn is_owned() -> bool {
        QUIT_OWNED.load(Ordering::SeqCst)
    }

    /// The first armed signal's arrival. Pin it ONCE outside a loop: a
    /// per-iteration future drops the subscription mid-gap.
    pub(crate) async fn signalled(mut self) -> QuitSignal {
        std::future::poll_fn(|cx| {
            for arm in &mut self.0 {
                if let std::task::Poll::Ready(fired) = arm.as_mut().poll(cx) {
                    return std::task::Poll::Ready(fired);
                }
            }
            std::task::Poll::Pending
        })
        .await
    }
}

/// One arm, its handler installed at the call. `None` when the signal was inherited
/// as ignored or its registration failed: an arm resolving on a non-event would
/// tear the painter down.
#[cfg(unix)]
fn arm_signal((kind, name): (tokio::signal::unix::SignalKind, &'static str)) -> Option<QuitArm> {
    let raw = kind.as_raw_value();
    if inherited_ignored(raw) {
        return None;
    }
    match tokio::signal::unix::signal(kind) {
        Ok(mut sig) => Some(Box::pin(async move {
            sig.recv().await;
            QuitSignal(raw)
        })),
        Err(e) => {
            tracing::error!(
                error = %e,
                signal = name,
                "signal handler registration failed — an external signal will not quit cleanly"
            );
            None
        }
    }
}

#[cfg(unix)]
fn inherited_ignored(raw: std::os::raw::c_int) -> bool {
    // SAFETY: a null `act` only reads the current disposition into `old`.
    unsafe {
        let mut old: libc::sigaction = std::mem::zeroed();
        libc::sigaction(raw, std::ptr::null(), &mut old) == 0 && old.sa_sigaction == libc::SIG_IGN
    }
}

/// Ctrl-C, Ctrl-Break and console close (the Windows twin of SIGHUP). Raw mode
/// turns Ctrl-C into a key, but "CTRL+BREAK is always treated as a signal"
/// (<https://learn.microsoft.com/en-us/windows/console/ctrl-c-and-ctrl-break-signals>),
/// and the close handler has [a few seconds](https://learn.microsoft.com/en-us/windows/console/handlerroutine)
/// before the OS ends the process, which a painter's teardown fits.
#[cfg(not(unix))]
fn windows_arms() -> Vec<QuitArm> {
    use tokio::signal::windows::{ctrl_break, ctrl_c, ctrl_close};
    let mut arms: Vec<QuitArm> = Vec::new();
    macro_rules! arm {
        ($register:expr, $name:literal) => {
            match $register {
                Ok(mut sig) => arms.push(Box::pin(async move {
                    sig.recv().await;
                    QuitSignal()
                })),
                Err(e) => tracing::error!(
                    error = %e,
                    signal = $name,
                    "console handler registration failed — an external signal will not quit cleanly"
                ),
            }
        };
    }
    arm!(ctrl_c(), "Ctrl-C");
    arm!(ctrl_break(), "Ctrl-Break");
    arm!(ctrl_close(), "console close");
    arms
}

#[cfg(test)]
mod tests {
    use super::*;
    use pixtuoid_core::{Reducer, Transport};
    use std::time::SystemTime;

    // The shared derivation, NOT a copy: a test-local restatement structurally
    // couldn't catch the impl diverging from `floor_seed`.
    fn floor_seed(i: usize) -> u64 {
        pixtuoid_scene::floor::floor_seed(i)
    }

    fn classic() -> Plan {
        Plan::Classic {
            reason: crate::graphics::ClassicReason::NoAnswer,
        }
    }

    fn term(width: u16, height: u16) -> TermSize {
        TermSize { width, height }
    }

    /// Floor 0's desks in classic's office on a `cols`×`rows` terminal.
    fn ground_floor(cols: u16, rows: u16) -> usize {
        floor_capacities(&classic().seat_extents(term(cols, rows)))[0]
    }

    #[test]
    fn format_source_death_strips_terminal_escapes_from_both_fields() {
        let d = SourceDeath::new(
            "codex\u{1b}]0;pwned\u{7}",
            "open /tmp/a\u{1b}[2Jb.jsonl: \u{1b}[31mboom\u{7}",
        );
        let out = format_source_death(&d);
        assert!(
            !out.chars().any(|c| c.is_control()),
            "no control chars may survive into the headless terminal line: {out:?}"
        );
        assert!(out.contains("source 'codex]0;pwned' died"), "got {out:?}");
        assert!(
            out.contains("open /tmp/a[2Jb.jsonl: [31mboom"),
            "got {out:?}"
        );
    }

    #[test]
    fn unseen_deaths_yields_each_death_exactly_once() {
        let mut seen = 0usize;
        let one = vec![SourceDeath::new("codex", "boom")];
        assert_eq!(unseen_deaths(&one, &mut seen).len(), 1);
        assert_eq!(seen, 1);

        let two = vec![
            SourceDeath::new("codex", "boom"),
            SourceDeath::new("claude-code", "bind"),
        ];
        let fresh = unseen_deaths(&two, &mut seen);
        assert_eq!(fresh.len(), 1);
        assert_eq!(fresh[0].source, "claude-code");

        assert!(unseen_deaths(&two, &mut seen).is_empty());
    }

    #[test]
    fn capacity_for_normal_terminal() {
        let cap = ground_floor(192, 48);
        assert!(cap > 0);
    }

    #[test]
    fn capacity_for_small_terminal() {
        let cap = ground_floor(80, 35);
        assert!(cap > 0, "80x35 should fit at least one desk");
    }

    #[test]
    fn capacity_for_tiny_terminal_returns_zero() {
        assert_eq!(ground_floor(10, 10), 0);
    }

    #[test]
    fn capacity_for_zero_rows_returns_zero() {
        assert_eq!(ground_floor(192, 0), 0);
    }

    /// The notice advertises `min_terminal_size()`; boot capacity computes the buffer
    /// back from rows. If the two ever disagree on the footer reserve, the advertised
    /// size seeds zero desks — the #803 silent over/under-seed class, other direction.
    #[test]
    fn the_advertised_minimum_seats_someone_through_the_boot_capacity_path() {
        let (cols, rows) = crate::tui::renderer::min_terminal_size();
        assert!(
            ground_floor(cols, rows) > 0,
            "the advertised minimum {cols}x{rows} seeds no desks through floor_capacities"
        );
    }

    #[test]
    fn capacity_matches_renderer_formula() {
        let cols: u16 = 160;
        let rows: u16 = 50;
        let (buf_w, buf_h) = crate::tui::renderer::scene_buf_size(cols, rows);
        let expected = pixtuoid_scene::layout::SceneLayout::compute(
            pixtuoid_scene::layout::Viewport::full(buf_w, buf_h),
            None,
            0,
        )
        .map(|l| l.home_desks.len())
        .unwrap_or(0);
        assert_eq!(ground_floor(cols, rows), expected);
    }

    #[test]
    fn seed_can_produce_distinct_capacities() {
        let mut found = false;
        'outer: for cols in [120u16, 140, 160, 180, 200, 220, 240] {
            for rows in [30u16, 36, 40, 48, 56, 64] {
                let unique: std::collections::HashSet<usize> =
                    floor_capacities(&classic().seat_extents(term(cols, rows)))
                        .into_iter()
                        .collect();
                if unique.len() > 1 {
                    found = true;
                    break 'outer;
                }
            }
        }
        assert!(
            found,
            "expected at least one terminal size in the swept range where \
             per-floor seeds produce distinct capacities"
        );
    }

    #[test]
    fn resolve_boot_caps_headless_honors_cap_unclamped_interactive_clamps() {
        assert_eq!(
            resolve_boot_caps(Some(99), None, || panic!("headless must not measure")),
            [99; MAX_FLOORS]
        );
        assert_eq!(
            resolve_boot_caps(None, None, || panic!("headless must not measure")),
            [FALLBACK_DESKS; MAX_FLOORS]
        );
        let measured = boot_capacities_for(classic(), term(192, 48));
        assert!(measured.iter().all(|&c| c > 4), "{measured:?}");
        assert_eq!(
            resolve_boot_caps(Some(4), Some(classic()), || term(192, 48)),
            [4; MAX_FLOORS]
        );
        assert_eq!(
            resolve_boot_caps(None, Some(classic()), || term(192, 48)),
            measured
        );
    }

    /// The cutaway's scale rounds up, so its office can hold fewer desks than
    /// classic's on the same terminal: the boot seed is its own office's, or it
    /// seats agents at desks the cutaway never paints.
    #[test]
    fn a_cutaway_boot_seeds_no_desk_its_office_lacks() {
        use crate::graphics::{CellSize, ImageProtocol, cutaway_fit};
        let (cols, rows) = (120, 40);
        let cell = CellSize { w: 6, h: 12 };
        let area = crate::tui::renderer::scene_rect(ratatui::layout::Rect::new(0, 0, cols, rows));
        let density = pixtuoid_scene::sprite::format::Density::new(4).expect("nonzero");
        let fit = cutaway_fit(cell, area.as_size(), density).expect("fits");
        assert_eq!(fit.scale().get(), 8);
        let cutaway = Plan::Cutaway(crate::graphics::CutawayPlan {
            fit,
            route: crate::graphics::Route::direct(ImageProtocol::Kitty, false),
            cell,
            window_cell: None,
            chosen: crate::graphics::Chosen::Answer,
        });
        let seed = resolve_boot_caps(None, Some(cutaway), || term(cols, rows));
        let painted = fit.logical();
        for (i, &seeded) in seed.iter().enumerate() {
            let desks = pixtuoid_scene::floor::floor_capacity(
                pixtuoid_scene::layout::Viewport::from(painted),
                floor_seed(i),
            );
            assert!(seeded <= desks, "floor {i}: seeds {seeded} of {desks}");
        }
        let classic = resolve_boot_caps(None, Some(classic()), || term(cols, rows));
        assert!(
            classic.iter().zip(&seed).any(|(c, s)| c > s),
            "classic's seed would over-seed here: {classic:?} vs {seed:?}"
        );
    }

    /// A run that names the classic over a terminal that draws the cutaway
    /// can switch to it, so its boot seeds no desk either office lacks.
    #[test]
    fn a_switchable_boot_seeds_no_desk_either_look_lacks() {
        use crate::graphics::{CellSize, ImageProtocol, cutaway_fit};
        let (cols, rows) = (120, 40);
        let cell = CellSize { w: 6, h: 12 };
        let area = crate::tui::renderer::scene_rect(ratatui::layout::Rect::new(0, 0, cols, rows));
        let density = pixtuoid_scene::sprite::format::Density::new(4).expect("nonzero");
        let fit = cutaway_fit(cell, area.as_size(), density).expect("fits");
        let named = Plan::ClassicNamed {
            cutaway: Some(crate::graphics::CutawayPlan {
                fit,
                route: crate::graphics::Route::direct(ImageProtocol::Kitty, false),
                cell,
                window_cell: None,
                chosen: crate::graphics::Chosen::Answer,
            }),
        };
        let seed = resolve_boot_caps(None, Some(named), || term(cols, rows));
        let painted = fit.logical();
        for (i, &seeded) in seed.iter().enumerate() {
            let desks = pixtuoid_scene::floor::floor_capacity(
                pixtuoid_scene::layout::Viewport::from(painted),
                floor_seed(i),
            );
            assert!(
                seeded <= desks,
                "floor {i}: seeds {seeded} of the cutaway's {desks}"
            );
        }
    }

    #[test]
    fn floor_capacities_uses_each_floor_seed() {
        let office = classic().seat_extents(term(192, 48))[pixtuoid_scene::look::LookKind::Classic]
            .expect("the classic's office");
        let expected: [usize; MAX_FLOORS] = std::array::from_fn(|i| {
            pixtuoid_scene::floor::floor_capacity(
                pixtuoid_scene::layout::Viewport::from(office),
                floor_seed(i),
            )
        });
        assert_eq!(
            floor_capacities(&classic().seat_extents(term(192, 48))),
            expected
        );
    }

    /// A queue nobody drains: the pushes past its capacity are refused and
    /// counted, the stall is flagged, and the lines it kept are the first ones,
    /// in order.
    #[tokio::test]
    async fn a_full_log_queue_refuses_and_counts_past_its_capacity() {
        const CAP: usize = 4;
        const OVER: usize = 3;
        let (queue, mut lines) = LogQueue::bounded(CAP);
        let sent: Vec<String> = (0..CAP + OVER).map(|n| format!("line {n}")).collect();
        let taken: Vec<bool> = sent.iter().map(|line| queue.push(line.clone())).collect();
        assert_eq!(taken, [[true; CAP].as_slice(), &[false; OVER]].concat());
        assert_eq!(queue.unwritten(), CAP + OVER);
        tokio::time::timeout(std::time::Duration::from_secs(5), queue.stalled())
            .await
            .expect("a refused push flags the stall");
        let kept: Vec<String> = std::iter::from_fn(|| lines.try_recv().ok()).collect();
        assert_eq!(kept, sent[..CAP]);
    }

    #[test]
    fn a_transition_log_writes_a_scene_again_only_once_it_changed() {
        let mut log = TransitionLog::default();
        let mut scene = SceneState::new([8; MAX_FLOORS]);
        assert_eq!(log.line(&scene).as_deref(), Some("agents=[] daemons=[]"));
        assert_eq!(log.line(&scene), None, "a sweep that changed nothing");
        Reducer::new().apply(
            &mut scene,
            pixtuoid_core::source::AgentEvent::SessionStart {
                agent_id: pixtuoid_core::AgentId::from_transcript_path("/p/a.jsonl"),
                source: "claude-code".into(),
                session_id: "s".into(),
                cwd: std::path::PathBuf::from("/repo"),
                parent_id: None,
            },
            SystemTime::now(),
            Transport::Hook,
        );
        assert!(log.line(&scene).is_some());
    }

    #[test]
    fn summarize_reports_each_activity_state() {
        use pixtuoid_core::AgentId;
        use pixtuoid_core::source::AgentEvent;

        let mut scene = SceneState::new([8; MAX_FLOORS]);
        let mut reducer = Reducer::new();
        let now = SystemTime::now();

        let seat = |reducer: &mut Reducer, scene: &mut SceneState, id: AgentId| {
            reducer.apply(
                scene,
                AgentEvent::SessionStart {
                    agent_id: id,
                    source: "claude-code".into(),
                    session_id: "s".into(),
                    cwd: std::path::PathBuf::from("/repo"),
                    parent_id: None,
                },
                now,
                Transport::Hook,
            );
        };

        let a = AgentId::from_transcript_path("/p/a.jsonl");
        seat(&mut reducer, &mut scene, a);
        reducer.apply(
            &mut scene,
            AgentEvent::tool_use_start(a, Some("t1".into()), Some("Edit: foo.rs".into())),
            now,
            Transport::Hook,
        );

        let b = AgentId::from_transcript_path("/p/b.jsonl");
        seat(&mut reducer, &mut scene, b);
        reducer.apply(
            &mut scene,
            AgentEvent::user_action_request(
                b,
                Some("permission".into()),
                pixtuoid_core::source::RequestKeys::default(),
            ),
            now,
            Transport::Hook,
        );

        let c = AgentId::from_transcript_path("/p/c.jsonl");
        seat(&mut reducer, &mut scene, c);

        // An open turn between items: running, with no tool token.
        let d = AgentId::from_parts("opencode", "ses_d");
        reducer.apply(
            &mut scene,
            AgentEvent::SessionStart {
                agent_id: d,
                source: "opencode".into(),
                session_id: "ses_d".into(),
                cwd: std::path::PathBuf::from("/turn"),
                parent_id: None,
            },
            now,
            Transport::Hook,
        );
        reducer.apply(
            &mut scene,
            AgentEvent::TurnStart {
                agent_id: d,
                turn: pixtuoid_core::state::TurnKey::Seq(1),
                at: None,
            },
            now,
            Transport::Hook,
        );

        // Walking out, whatever it last did.
        let e = AgentId::from_transcript_path("/p/e.jsonl");
        seat(&mut reducer, &mut scene, e);
        reducer.apply(
            &mut scene,
            AgentEvent::tool_use_start(e, Some("t2".into()), Some("Bash: ls".into())),
            now,
            Transport::Hook,
        );
        scene.agents.get_mut(&e).expect("seated").exiting_at = Some(now);

        let summary = summarize(&scene);
        assert!(summary.contains(":exiting"), "got: {summary}");
        let turn = summary
            .split(['[', ',', ']'])
            .find(|e| e.trim_start().starts_with("oc\u{b7}turn@"))
            .unwrap_or_else(|| panic!("no open-turn agent in {summary}"));
        assert!(turn.ends_with(":running"), "got: {summary}");
        assert!(summary.starts_with("agents=["), "got: {summary}");
        assert!(summary.contains("running(Edit: foo.rs)"), "got: {summary}");
        assert!(
            summary.contains("requires_action(permission)"),
            "got: {summary}"
        );
        assert!(summary.contains(":idle"), "got: {summary}");
        assert!(summary.contains('@'), "got: {summary}");
    }

    /// A multi-line tool detail and reason keep their words apart, as on the
    /// tooltip card.
    #[test]
    fn summarize_keeps_a_multi_line_details_words_apart() {
        use pixtuoid_core::AgentId;
        use pixtuoid_core::source::AgentEvent;

        let mut scene = SceneState::new([8; MAX_FLOORS]);
        let mut reducer = Reducer::new();
        let now = SystemTime::now();
        let start = |reducer: &mut Reducer, scene: &mut SceneState, id: AgentId| {
            reducer.apply(
                scene,
                AgentEvent::SessionStart {
                    agent_id: id,
                    source: "claude-code".into(),
                    session_id: "s".into(),
                    cwd: std::path::PathBuf::from("/repo"),
                    parent_id: None,
                },
                now,
                Transport::Hook,
            );
        };
        let running = AgentId::from_transcript_path("/p/run.jsonl");
        start(&mut reducer, &mut scene, running);
        reducer.apply(
            &mut scene,
            AgentEvent::tool_use_start(running, None, Some("Bash: cd a\nb\tc".into())),
            now,
            Transport::Hook,
        );
        let asking = AgentId::from_transcript_path("/p/ask.jsonl");
        start(&mut reducer, &mut scene, asking);
        reducer.apply(
            &mut scene,
            AgentEvent::user_action_request(
                asking,
                Some("allow\r\nthis\tone".into()),
                pixtuoid_core::source::RequestKeys::default(),
            ),
            now,
            Transport::Hook,
        );

        let summary = summarize(&scene);
        assert!(summary.contains("running(Bash: cd a b c)"), "{summary}");
        assert!(
            summary.contains("requires_action(allow this one)"),
            "{summary}"
        );
    }

    /// A desk counts on from the floors below it; an unseated agent has none to
    /// show.
    #[test]
    fn summarize_numbers_desks_across_floors_and_shows_an_unseated_agent_deskless() {
        use pixtuoid_core::AgentId;
        use pixtuoid_core::source::AgentEvent;
        let mut caps = [0; MAX_FLOORS];
        caps[..2].copy_from_slice(&[1, 1]);
        let mut scene = SceneState::new(caps);
        let mut reducer = Reducer::new();
        let now = SystemTime::now();
        for (i, repo) in ["a", "b", "c"].into_iter().enumerate() {
            reducer.apply(
                &mut scene,
                AgentEvent::SessionStart {
                    agent_id: AgentId::from_transcript_path(&format!("/p/{repo}.jsonl")),
                    source: "claude-code".into(),
                    session_id: repo.into(),
                    cwd: std::path::PathBuf::from("/").join(repo),
                    parent_id: None,
                },
                now + std::time::Duration::from_secs(i as u64),
                Transport::Hook,
            );
        }
        let summary = summarize(&scene);
        for agent in ["cc\u{b7}a@0:idle", "cc\u{b7}b@1:idle", "cc\u{b7}c@-:idle"] {
            assert!(summary.contains(agent), "{agent} in {summary}");
        }
    }

    /// Sessions no folder names read alike but for their suffixes, whichever
    /// floor each is on.
    #[test]
    fn summarize_tells_namesakes_apart() {
        use pixtuoid_core::AgentId;
        use pixtuoid_core::source::AgentEvent;
        use pixtuoid_scene::nameplate::Suffix;
        let mut scene = SceneState::uniform(1);
        let mut reducer = Reducer::new();
        let ids = ["a", "b"].map(|session| AgentId::from_parts("claude-code", session));
        for agent_id in ids {
            let start = AgentEvent::SessionStart {
                agent_id,
                source: "claude-code".into(),
                session_id: "s".into(),
                cwd: "/".into(),
                parent_id: None,
            };
            reducer.apply(&mut scene, start, SystemTime::now(), Transport::Hook);
        }
        let summary = summarize(&scene);
        for (desk, id) in ids.into_iter().enumerate() {
            let agent = format!("cc{}@{desk}:idle", Suffix::of(id).tail());
            assert!(summary.contains(&agent), "{agent} in {summary}");
        }
    }

    #[test]
    fn summarize_reports_daemon_presence() {
        use pixtuoid_core::source::daemon::{
            DaemonInstanceKey, DaemonPresenceUpdate, apply_presence,
        };
        use pixtuoid_core::state::DaemonInstanceId;

        let mut scene = SceneState::new([8; MAX_FLOORS]);
        let now = SystemTime::now();
        let gw = DaemonInstanceKey::new(
            "openclaw",
            DaemonInstanceId::new("18789").expect("non-empty"),
        );

        assert!(
            summarize(&scene).contains("daemons=[]"),
            "got: {}",
            summarize(&scene)
        );

        apply_presence(
            &mut scene,
            &gw,
            DaemonPresenceUpdate::GatewayUp { pid: Some(4242) },
            now,
        );
        assert!(
            summarize(&scene).contains("daemons=[openclaw@18789:idle]"),
            "got: {}",
            summarize(&scene)
        );

        apply_presence(
            &mut scene,
            &gw,
            DaemonPresenceUpdate::TurnStarted {
                turn: pixtuoid_core::state::TurnKey::Id("r".into()),
            },
            now,
        );
        assert!(
            summarize(&scene).contains("daemons=[openclaw@18789:running]"),
            "got: {}",
            summarize(&scene)
        );

        // TurnFailed drains the in-flight turn, so the later GatewayDown still reads down.
        apply_presence(
            &mut scene,
            &gw,
            DaemonPresenceUpdate::TurnFailed {
                turn: pixtuoid_core::state::TurnKey::Id("r".into()),
            },
            now,
        );
        assert!(
            summarize(&scene).contains("daemons=[openclaw@18789:degraded]"),
            "got: {}",
            summarize(&scene)
        );

        apply_presence(&mut scene, &gw, DaemonPresenceUpdate::GatewayDown, now);
        assert!(
            summarize(&scene).contains("daemons=[openclaw@18789:down]"),
            "got: {}",
            summarize(&scene)
        );
    }

    #[test]
    fn summarize_names_a_reasonless_requires_action_bare() {
        use pixtuoid_core::AgentId;
        use pixtuoid_core::source::AgentEvent;

        let mut scene = SceneState::new([8; MAX_FLOORS]);
        let mut reducer = Reducer::new();
        let now = SystemTime::now();
        let id = AgentId::from_parts("cc", "bare");
        for event in [
            AgentEvent::SessionStart {
                agent_id: id,
                source: "claude-code".into(),
                session_id: "s".into(),
                cwd: PathBuf::from("/r"),
                parent_id: None,
            },
            AgentEvent::user_action_request(
                id,
                None,
                pixtuoid_core::source::RequestKeys::default(),
            ),
        ] {
            reducer.apply(&mut scene, event, now, Transport::Hook);
        }

        let out = summarize(&scene);
        assert!(out.contains(":requires_action]"), "{out}");
    }

    #[test]
    fn summarize_names_a_detailless_running_bare() {
        use pixtuoid_core::AgentId;
        use pixtuoid_core::source::AgentEvent;

        let mut scene = SceneState::new([8; MAX_FLOORS]);
        let mut reducer = Reducer::new();
        let now = SystemTime::now();
        let id = AgentId::from_parts("cc", "plain");
        for event in [
            AgentEvent::SessionStart {
                agent_id: id,
                source: "claude-code".into(),
                session_id: "s".into(),
                cwd: PathBuf::from("/r"),
                parent_id: None,
            },
            AgentEvent::tool_use_start(id, Some("t".into()), None),
        ] {
            reducer.apply(&mut scene, event, now, Transport::Hook);
        }

        let out = summarize(&scene);
        assert!(out.contains(":running]"), "{out}");
    }

    #[test]
    fn summarize_strips_terminal_escapes_from_untrusted_fields() {
        use pixtuoid_core::AgentId;
        use pixtuoid_core::source::AgentEvent;

        let mut scene = SceneState::new([8; MAX_FLOORS]);
        let mut reducer = Reducer::new();
        let now = SystemTime::now();
        let id = AgentId::from_parts("cc", "esc");
        // The label derives from the cwd basename — an attacker-controlled path can
        // smuggle an OSC set-title + BEL sequence.
        reducer.apply(
            &mut scene,
            AgentEvent::SessionStart {
                agent_id: id,
                source: "claude-code".into(),
                session_id: "s".into(),
                cwd: std::path::PathBuf::from("/repo\u{1b}]0;pwned\u{7}"),
                parent_id: None,
            },
            now,
            Transport::Hook,
        );
        reducer.apply(
            &mut scene,
            AgentEvent::user_action_request(
                id,
                Some("needs \u{1b}[2J approval".to_string()),
                pixtuoid_core::source::RequestKeys::default(),
            ),
            now,
            Transport::Hook,
        );

        let out = summarize(&scene);
        assert!(
            !out.chars().any(|c| c.is_control()),
            "summary must carry no control chars (terminal-escape injection): {out:?}"
        );
        assert!(out.contains("repo]0;pwned"), "got: {out}");
        assert!(out.contains("needs [2J approval"), "got: {out}");
    }

    #[test]
    fn explicit_cap_clamps_to_layout_capacity_not_above() {
        let base = boot_capacities_for(classic(), term(192, 48));
        let layout_max = *base.iter().max().unwrap();
        assert_eq!(
            cap_capacities(base, Some(layout_max + 100)),
            base,
            "cap above layout capacity must clamp down to the layout, not inflate"
        );
        assert!(cap_capacities(base, Some(1)).iter().all(|&c| c <= 1));
        assert_eq!(cap_capacities(base, None), base);
    }

    /// A read still running when a quit comes is left behind, not waited for.
    #[test]
    fn a_quit_leaves_blocking_work_behind() {
        /// Past [`EXIT_WAIT`](crate::EXIT_WAIT), so a quit that waits for this
        /// work fails, not hangs.
        const HELD: std::time::Duration = std::time::Duration::from_secs(10);
        let (_release, held) = std::sync::mpsc::channel::<()>();
        let (done, is_done) = std::sync::mpsc::channel();
        on_runtime(|rt| {
            rt.block_on(async {
                let (up, is_up) = tokio::sync::oneshot::channel();
                tokio::task::spawn_blocking(move || {
                    let _ = up.send(());
                    let _ = done.send(held.recv_timeout(HELD));
                });
                is_up.await.expect("it runs");
            });
        })
        .expect("a runtime");
        let waited = is_done.try_recv();
        let running = Err(std::sync::mpsc::TryRecvError::Empty);
        assert_eq!(waited, running, "the quit waited for its blocking work");
    }

    #[test]
    fn connected_sources_set_get_snapshot() {
        let cs = ConnectedSources::new(HashSet::from(["claude-code".to_string()]));
        assert!(cs.is_connected("claude-code"));
        assert!(!cs.is_connected("codex"));
        cs.set("codex", true);
        assert!(cs.is_connected("codex"));
        cs.set("claude-code", false);
        assert!(!cs.is_connected("claude-code"));
        assert_eq!(cs.snapshot(), HashSet::from(["codex".to_string()]));
    }
}

/// Armed quit arms catch a signal raised before they are first polled — the
/// window between arming and the loop that listens. The dispositions are
/// process-wide (<https://man7.org/linux/man-pages/man7/signal.7.html#DESCRIPTION>),
/// which only nextest's process per test isolates
/// (<https://nexte.st/docs/design/how-it-works/>).
#[cfg(all(test, unix))]
mod quit_arms {
    use super::{QUIT_SIGNALS, QuitArms, QuitSignal};

    /// A test never reads ambient state.
    fn default_dispositions() {
        for (kind, _) in QUIT_SIGNALS {
            // SAFETY: resetting a disposition before any arm exists.
            unsafe {
                libc::signal(kind.as_raw_value(), libc::SIG_DFL);
            }
        }
    }

    #[tokio::test]
    async fn a_signal_before_the_first_poll_is_caught_not_fatal() {
        default_dispositions();
        let arms = QuitArms::arm();
        for (kind, _) in QUIT_SIGNALS {
            // SAFETY: raising a signal this process handles from here on.
            unsafe {
                libc::raise(kind.as_raw_value());
            }
        }
        arms.signalled().await;
    }

    #[tokio::test]
    async fn any_one_signal_alone_is_a_quit_and_is_the_one_that_fired() {
        default_dispositions();
        for (kind, name) in QUIT_SIGNALS {
            let mut quit = Box::pin(QuitArms::arm().signalled());
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(100), &mut quit)
                    .await
                    .is_err(),
                "signalled() resolved with no signal raised"
            );
            // SAFETY: raising a signal this process handles from here on.
            unsafe {
                libc::raise(kind.as_raw_value());
            }
            let fired = tokio::time::timeout(std::time::Duration::from_secs(5), quit)
                .await
                .unwrap_or_else(|_| panic!("{name} did not quit"));
            assert_eq!(fired, QuitSignal(kind.as_raw_value()), "{name}");
        }
    }

    #[tokio::test]
    async fn a_signal_inherited_as_ignored_stays_ignored() {
        for (kind, name) in QUIT_SIGNALS {
            let raw = kind.as_raw_value();
            // SAFETY: process-wide disposition; the test raises only this signal.
            unsafe {
                libc::signal(raw, libc::SIG_IGN);
            }
            let mut quit = Box::pin(QuitArms::arm().signalled());
            // SAFETY: the signal is ignored.
            unsafe {
                libc::raise(raw);
            }
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(200), &mut quit)
                    .await
                    .is_err(),
                "an ignored {name} must not quit"
            );
        }
    }

    #[tokio::test]
    async fn a_registration_the_runtime_refuses_arms_nothing() {
        use tokio::signal::unix::SignalKind;
        assert!(super::arm_signal((SignalKind::from_raw(libc::SIGKILL), "SIGKILL")).is_none());
    }

    /// The kernel's own verdict on a re-raised signal, read from a child that
    /// raises it: a fork, because the raise ends the process. The child starts
    /// with the signal ignored, so only `reraise`'s own reset can end it.
    #[test]
    fn reraise_ends_the_process_by_the_signal() {
        for raw in [libc::SIGTERM, libc::SIGHUP] {
            // SAFETY: the child only resets a disposition and raises, then
            // `_exit`s if the raise returned.
            let status = unsafe {
                let pid = libc::fork();
                assert!(pid >= 0, "fork");
                if pid == 0 {
                    libc::signal(raw, libc::SIG_IGN);
                    QuitSignal(raw).reraise();
                    libc::_exit(0);
                }
                let mut status = 0;
                assert_eq!(libc::waitpid(pid, &mut status, 0), pid);
                status
            };
            assert!(
                libc::WIFSIGNALED(status) && libc::WTERMSIG(status) == raw,
                "signal {raw}: wait status {status:#x}"
            );
        }
    }
}
