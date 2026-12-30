pub(crate) mod cutaway;
pub(crate) mod geometry;
pub(crate) mod hit_test;
pub(crate) mod renderer;
pub(crate) mod tui_renderer;

use std::io::stdout;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result};
use crossterm::cursor::Show;
use crossterm::event::{
    DisableBracketedPaste, DisableFocusChange, DisableMouseCapture, EnableFocusChange,
    EnableMouseCapture, Event, EventStream, KeyCode, KeyEventKind, MouseButton, MouseEventKind,
};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use futures_util::StreamExt;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use tokio::time::MissedTickBehavior;

use tui_renderer::TuiRenderer;

use crate::panels::{
    ClickCtx, FloorNav, KeyAction, KeyCtx, ModalState, PointerEvent, apply_key_action,
    dispatch_key, mouse_ladder, ui_state,
};
use crate::runtime::{QuitArms, QuitSignal, SceneRx};
use pixtuoid_scene::hit::HitAction;
use pixtuoid_scene::{pet, theme};

/// Windows delivers Press AND Release per keystroke, so without this guard every key
/// double-fires there — [`keys::PAUSE`](crate::panels::keys::PAUSE) would pause then
/// instantly unpause. Inert on Unix, which is why a local green run is no evidence.
/// Pinned by `only_press_events_dispatch`.
fn should_dispatch_key(kind: KeyEventKind) -> bool {
    kind == KeyEventKind::Press
}

/// What the terminal's help lists beside the shared shortcuts, when
/// [`TuiRenderer::offers_walkable_debug`] says it does.
pub(crate) static WALKABLE_SHORTCUTS: std::sync::LazyLock<[crate::panels::widgets::Shortcut; 1]> =
    std::sync::LazyLock::new(|| {
        [crate::panels::widgets::shortcut(
            crate::panels::keys::WALKABLE,
            "walkable / approach / route debug",
        )]
    });

/// Flip the half-block painter's walkable debug layer on
/// [`keys::WALKABLE`](crate::panels::keys::WALKABLE); whether it did. It does
/// when no panel owns input and the last frame was the half-blocks
/// ([`TuiRenderer::offers_walkable_debug`]), which alone draw that layer.
pub(crate) fn toggle_walkable_debug<B: ratatui::backend::Backend<Error: Send + Sync + 'static>>(
    renderer: &mut TuiRenderer<B>,
    code: KeyCode,
    modal: &ModalState,
) -> bool {
    let toggles = renderer.offers_walkable_debug()
        && code == crate::panels::keys::WALKABLE
        && !modal.any_open();
    if toggles {
        let on = renderer.debug_walkable();
        renderer.set_debug_walkable(!on);
    }
    toggles
}

/// What a key does: the terminal's own
/// [`keys::WALKABLE`](crate::panels::keys::WALKABLE) first, which neither the
/// window nor the cutaway share, then the shared dispatch.
pub(crate) fn route_key<B: ratatui::backend::Backend<Error: Send + Sync + 'static>>(
    renderer: &mut TuiRenderer<B>,
    (code, mods): (KeyCode, crossterm::event::KeyModifiers),
    modal: ModalState,
    floor: FloorNav,
) -> KeyAction {
    if toggle_walkable_debug(renderer, code, &modal) {
        KeyAction::None
    } else {
        dispatch_key(code, mods, modal, floor)
    }
}

/// The per-floor desk-capacity sweep, memoized on its own inputs.
///
/// `floor_capacity` runs a FULL `SceneLayout::compute` — walkable-mask stamp plus
/// coarse BFS, quadratic in buffer area — once per floor and office, and keeps the
/// fewest `home_desks.len()`. It is a pure function of the run's [`Offices`] and
/// `desk_cap`, so a repeat with identical inputs could only publish the same values.
struct FloorCapacitySweep {
    last: Option<(Offices, Option<usize>)>,
}

/// The office each look a run can draw lays out, where it has one.
type Offices =
    enum_map::EnumMap<pixtuoid_scene::look::LookKind, Option<pixtuoid_scene::layout::Size>>;

impl FloorCapacitySweep {
    fn new() -> Self {
        Self { last: None }
    }

    /// Returns whether it actually recomputed (`false` = served from the memo).
    fn publish(
        &mut self,
        offices: Offices,
        desk_cap: Option<usize>,
        caps: &tokio::sync::watch::Sender<[usize; pixtuoid_core::state::MAX_FLOORS]>,
    ) -> bool {
        if self.last == Some((offices, desk_cap)) {
            return false;
        }
        self.last = Some((offices, desk_cap));
        let seats =
            crate::runtime::cap_capacities(crate::runtime::floor_capacities(&offices), desk_cap);
        crate::runtime::pipeline::publish_floor_caps(caps, seats);
        true
    }
}

impl<B: ratatui::backend::Backend<Error: Send + Sync + 'static>> crate::panels::Host
    for TuiRenderer<B>
{
    fn set_theme(&mut self, theme: &'static theme::Theme) {
        TuiRenderer::set_theme(self, theme);
    }

    fn set_look(&mut self, look: pixtuoid_scene::look::LookKind) -> anyhow::Result<()> {
        TuiRenderer::set_look(self, look)
    }

    fn navigate_floor(&mut self, floor: usize, now: SystemTime) {
        TuiRenderer::navigate_floor(self, floor, now);
    }

    fn redraw(&mut self) -> anyhow::Result<()> {
        TuiRenderer::redraw(self)
    }
}

pub(crate) type Term = Terminal<CrosstermBackend<FrameOut>>;

/// The terminal's output, held a frame at a time, from [`FrameOut::begin`] to
/// [`FrameOut::present`]: the frame's text and images reach the terminal in
/// one write, inside a synchronized update (mode 2026) where it has one, so
/// it never shows a frame half drawn. Outside a frame writes pass straight
/// through. Clones share one buffer, so the text and the images interleave
/// in the order they were written.
#[derive(Clone)]
pub(crate) struct FrameOut(Arc<std::sync::Mutex<Held>>);

impl std::fmt::Debug for FrameOut {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let held = self.held();
        f.debug_struct("FrameOut")
            .field("holding", &held.holding)
            .field("sync", &held.sync)
            .finish_non_exhaustive()
    }
}

struct Held {
    out: Box<dyn std::io::Write + Send>,
    /// This frame's bytes; its capacity kept across frames.
    frame: Vec<u8>,
    holding: bool,
    /// Wrap each frame in `CSI ? 2026 h` / `l`.
    sync: bool,
}

/// Begin and end synchronized update
/// (<https://github.com/contour-terminal/vt-extensions/blob/05050a11e793c8f4362bf4e34a59ed3f7e5105fe/synchronized-output.md#semantics>).
const BEGIN_SYNC: &[u8] = b"\x1b[?2026h";
const END_SYNC: &[u8] = b"\x1b[?2026l";

/// What ratatui writes for a frame that changes no cell, read off ratatui.
static UNCHANGED: std::sync::LazyLock<Vec<u8>> = std::sync::LazyLock::new(|| {
    use ratatui::backend::Backend as _;
    let mut bytes = Vec::new();
    let mut backend = CrosstermBackend::new(&mut bytes);
    // Neither fails: a `Vec` takes every write.
    let _ = backend.draw(std::iter::empty());
    let _ = backend.hide_cursor();
    bytes
});

impl FrameOut {
    /// `out`, a frame at a time; inside a synchronized update when `sync`.
    pub(crate) fn new(out: impl std::io::Write + Send + 'static, sync: bool) -> Self {
        Self(Arc::new(std::sync::Mutex::new(Held {
            out: Box::new(out),
            frame: Vec::new(),
            holding: false,
            sync,
        })))
    }

    fn held(&self) -> std::sync::MutexGuard<'_, Held> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Each frame goes out inside a synchronized update.
    pub(crate) fn synchronized(&self) -> bool {
        self.held().sync
    }

    /// Hold what is written until [`Self::present`].
    pub(crate) fn begin(&self) {
        let mut held = self.held();
        held.holding = true;
        held.frame.clear();
        if held.sync {
            held.frame.extend_from_slice(BEGIN_SYNC);
        }
    }

    /// Drop every later write: the terminal is gone.
    fn abandon(&self) {
        self.held().out = Box::new(std::io::sink());
    }

    /// Write what was held since [`Self::begin`] in one write, and flush; a
    /// frame that changes nothing isn't written.
    ///
    /// # Errors
    ///
    /// If the write or the flush fails.
    pub(crate) fn present(&self) -> std::io::Result<()> {
        let mut held = self.held();
        held.holding = false;
        // Even one that changes no cell has the terminal draw its window again:
        // kitty as its synchronized update ends
        // (<https://github.com/kovidgoyal/kitty/blob/1dadc7931b7ccfa1b05d2fbe044e1c094e766862/kitty/screen.c#L4145-L4150>),
        // Ghostty for any output
        // (<https://github.com/ghostty-org/ghostty/blob/83fb95624b0439ee660c2679b43b38c8b63769cd/src/termio/Termio.zig#L714-L716>).
        let drawn = held.frame.strip_prefix(BEGIN_SYNC).unwrap_or(&held.frame);
        if drawn.is_empty() || drawn == UNCHANGED.as_slice() {
            held.frame.clear();
        } else if held.sync {
            held.frame.extend_from_slice(END_SYNC);
        }
        let Held { out, frame, .. } = &mut *held;
        let wrote = out.write_all(frame).and_then(|()| out.flush());
        held.frame.clear();
        wrote
    }
}

impl std::io::Write for FrameOut {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let mut held = self.held();
        if held.holding {
            held.frame.extend_from_slice(buf);
            Ok(buf.len())
        } else {
            held.out.write(buf)
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        let mut held = self.held();
        if held.holding {
            Ok(())
        } else {
            held.out.flush()
        }
    }
}

/// Enters the terminal modes ATOMICALLY: a failure after raw mode is on rolls
/// the terminal all the way back, or the error path strands the user's shell echo-less
/// and/or on the alt screen. `Terminal::new`'s `.size()` query can fail too
/// (<https://github.com/ratatui/ratatui/blob/ratatui-core-v0.1.2/ratatui-core/src/terminal/init.rs#L124>).
/// `_armed` proves the quit arms came first, as a signal past this point killing the
/// process would strand the shell the same way.
///
/// # Errors
///
/// If the Windows console lacks VT support, or entering a terminal mode or the terminal size query fails.
pub(crate) fn setup_terminal(
    out: FrameOut,
    plan: crate::graphics::Plan,
    _armed: &QuitArms,
) -> Result<Term> {
    // On the WinAPI fallback (no VT), crossterm maps Color::Rgb to console attribute 0
    // (https://github.com/crossterm-rs/crossterm/blob/0.29/src/style/sys/windows.rs#L131-L132,
    // https://github.com/crossterm-rs/crossterm/blob/0.29/src/style/sys/windows.rs#L163-L164)
    // and the office renders black-on-black invisible. Gate, don't degrade.
    #[cfg(windows)]
    if !crossterm::ansi_support::supports_ansi() {
        anyhow::bail!(
            "pixtuoid needs a VT-capable terminal — use Windows Terminal \
             (or Windows 10 1703+ with VT processing enabled)"
        );
    }
    enable_raw_mode()?;
    let mut out = out;
    // Mouse capture drives the hover tooltip: terminals emit MouseEventKind::Moved on
    // cursor motion only while it is on
    // (https://github.com/crossterm-rs/crossterm/blob/0.29/src/event.rs#L328-L329).
    let entered = execute!(out, EnterAlternateScreen, EnableMouseCapture);
    // Bracketed, a paste is one `Event::Paste`, which the event loop ignores; else it is
    // typed keys, whose `q` quits and leaves the rest to the shell. Unix-only: on Windows
    // crossterm still reads it as keys (<https://github.com/crossterm-rs/crossterm/issues/737>),
    // and by default Windows Terminal stops warning before a multi-line one while the mode is on
    // (<https://github.com/microsoft/terminal/blob/105bb39c99541ebe0e3a52ba4e8815b6d2bac2b9/doc/cascadia/profiles.schema.json#L2523-L2525>).
    #[cfg(unix)]
    let entered = entered.and_then(|()| execute!(out, crossterm::event::EnableBracketedPaste));
    let entered = if plan.cutaway().is_some_and(|c| c.route.tmux()) {
        entered.and_then(|()| execute!(out, EnableFocusChange))
    } else {
        entered
    };
    if let Err(e) = entered {
        let _ = unwind_terminal_modes(&mut out, disable_raw_mode);
        return Err(e.into());
    }
    Terminal::new(CrosstermBackend::new(out)).map_err(|e| {
        let mut out = stdout();
        let _ = unwind_terminal_modes(&mut out, disable_raw_mode);
        e.into()
    })
}

/// THE terminal-mode unwind: the ONE definition of the order every exit path takes,
/// the panic hook in `app/crash.rs` included. It also unlinks every shared-memory
/// object this process published, and shows the cursor: release builds abort on
/// panic, so `Terminal`'s Drop, which would show it, never runs.
///
/// Every step runs even when an earlier one fails and the FIRST error is returned — a `?`
/// after the escape write would skip `disable_raw` exactly when it is needed most. And
/// DisableMouseCapture must run while raw mode is still ON: on Windows it restores the
/// input mode snapshotted at Enable time (raw-era), so after `disable_raw_mode` it re-raws
/// the console. Either slip strands the user's shell echo-less.
///
/// # Errors
///
/// If writing the graphics unwind or the mode and cursor escapes, or `disable_raw`, fails; every step still runs.
pub(crate) fn unwind_terminal_modes<W: std::io::Write>(
    out: &mut W,
    disable_raw: impl FnOnce() -> std::io::Result<()>,
) -> Result<()> {
    #[cfg(unix)]
    crate::graphics::shm::unlink_all();
    unwind_after(&crate::graphics::unwind_prelude(), out, disable_raw)
}

/// Writes `prelude`, then [`unwind_terminal_modes`]' sequence, so the images
/// go while the alt screen that holds them is still up.
fn unwind_after<W: std::io::Write>(
    prelude: &[u8],
    out: &mut W,
    disable_raw: impl FnOnce() -> std::io::Result<()>,
) -> Result<()> {
    // A frame cut short may have left a synchronized update open, which
    // would hold the screen after exit ([`BEGIN_SYNC`]).
    let images = out
        .write_all(END_SYNC)
        .and_then(|()| out.write_all(prelude));
    let seq = execute!(
        out,
        DisableFocusChange,
        DisableBracketedPaste,
        DisableMouseCapture,
        LeaveAlternateScreen
    );
    // Its own write: `execute!` stops at the first failed command
    // (https://github.com/crossterm-rs/crossterm/blob/0.29/src/macros.rs#L122, by
    // https://github.com/crossterm-rs/crossterm/blob/0.29/src/macros.rs#L71-L73).
    let cursor = execute!(out, Show);
    let raw = disable_raw();
    images?;
    seq?;
    cursor?;
    raw?;
    Ok(())
}

/// Restore the terminal modes and cursor that [`setup_terminal`] changed.
///
/// # Errors
///
/// If restoring the terminal modes or showing the cursor fails.
pub(crate) fn teardown_terminal(term: &mut Term, out: Option<&FrameOut>) -> Result<()> {
    let modes = unwind_terminal_modes(term.backend_mut(), disable_raw_mode);
    // The unwind's `Show` bypasses `Terminal`, whose hidden flag only its own
    // `show_cursor` clears; unconditional, so a failed mode restore leaves it clear.
    let cursor = term.show_cursor();
    if let (Err(_), Some(out)) = (&cursor, out) {
        // `Terminal`'s Drop shows the cursor again while its flag says hidden and
        // `eprintln!`s the failure, which panics on a stderr that left with the
        // terminal. The flag clears only on a successful show, so aim the writer
        // at a sink and show once more.
        out.abandon();
        let _ = term.show_cursor();
    }
    modes?;
    cursor?;
    Ok(())
}

pub(crate) struct TuiSession {
    pub scene_rx: SceneRx,
    pub pack: Arc<pixtuoid_scene::pack::OfficeArt>,
    /// What `boot_tui` planned to paint.
    pub plan: crate::graphics::Plan,
    /// How the office moves in each look, which `boot_tui` resolved beside
    /// the plan.
    pub motions: enum_map::EnumMap<pixtuoid_scene::look::LookKind, pixtuoid_scene::anim::Motion>,
    pub floor_caps: tokio::sync::watch::Sender<[usize; pixtuoid_core::state::MAX_FLOORS]>,
    pub theme: &'static theme::Theme,
    pub config_path: std::path::PathBuf,
    pub desk_cap: Option<usize>,
    pub pets: Vec<pet::Pet>,
    pub deaths_rx: tokio::sync::watch::Receiver<Vec<pixtuoid_core::source::manager::SourceDeath>>,
    /// The hook socket (Unix) / named pipe (Windows) the daemon bound.
    pub socket_path: std::path::PathBuf,
    /// The Sources panel's mutation seam: a change calls `connected.set(src, on)`, which
    /// the reducer task's reconciler observes (gate + graceful evict).
    pub connected: crate::runtime::ConnectedSources,
    /// Where the warn-floor log lives, for the Sources panel's drift history.
    pub log: crate::run_log::LogLocation,
    /// The sources this run's decode drift has named, for the footer nudge.
    pub drift: crate::doctor::DriftSeen,
    /// The persisted mute/volume, handed whole to `AudioController::new`.
    pub audio_cfg: crate::config::AudioConfig,
    pub first_run: bool,
}

struct TuiOffice<'r, B: ratatui::backend::Backend<Error: Send + Sync + 'static>> {
    renderer: &'r mut TuiRenderer<B>,
    at: (u16, u16),
    /// Whether the left button is held: a bare move carries nothing.
    held: bool,
    now: SystemTime,
}

impl<B: ratatui::backend::Backend<Error: Send + Sync + 'static>> crate::panels::Office
    for TuiOffice<'_, B>
{
    fn press(&mut self) {
        self.renderer.press(self.at.0, self.at.1, self.now);
    }

    fn moved(&mut self) {
        if self.held {
            self.renderer.drag(self.at.0, self.at.1);
        }
    }

    fn release(&mut self) -> Option<HitAction> {
        self.renderer.release(self.at.0, self.at.1)
    }

    fn pet(&mut self, kind: pet::PetKind) {
        self.renderer.pet(kind, self.now);
    }
}

/// `m` through the mouse ladder ([`crate::panels::mouse_ladder`]).
fn handle_mouse_event<B: ratatui::backend::Backend<Error: Send + Sync + 'static>>(
    m: crossterm::event::MouseEvent,
    ui: &mut ui_state::UiState,
    renderer: &mut TuiRenderer<B>,
    cx: ClickCtx<'_>,
    now: SystemTime,
) {
    let event = match m.kind {
        MouseEventKind::Down(MouseButton::Left) => PointerEvent::Press,
        MouseEventKind::Moved | MouseEventKind::Drag(MouseButton::Left) => PointerEvent::Move,
        MouseEventKind::Up(MouseButton::Left) => PointerEvent::Release,
        _ => return,
    };
    let at = (m.column, m.row);
    let mut office = TuiOffice {
        renderer: &mut *renderer,
        at,
        held: matches!(m.kind, MouseEventKind::Drag(MouseButton::Left)),
        now,
    };
    mouse_ladder(
        ui,
        event,
        Some(at),
        || crossterm::terminal::size().ok(),
        &mut office,
        cx,
    );
    renderer.set_mouse_pos(Some(at));
}

/// Hand `renderer` the half-blocks' painter on this terminal and the cutaway
/// `plan` names, each look moving as `motions` says, starting in the plan's.
fn paint_plan<B: ratatui::backend::Backend<Error: Send + Sync + 'static>>(
    renderer: &mut TuiRenderer<B>,
    (plan, motions): (
        crate::graphics::Plan,
        enum_map::EnumMap<pixtuoid_scene::look::LookKind, pixtuoid_scene::anim::Motion>,
    ),
    out: &FrameOut,
) {
    use pixtuoid_scene::look::LookKind;
    let (terminal, tmux) = crate::graphics::terminal_and_tmux();
    renderer.painted_by(crate::jank::Painter {
        look: LookKind::Classic.name(),
        scale: 1,
        tmux,
        terminal,
        sync: out.synchronized(),
    });
    let tiles = plan
        .cutaway()
        .map(|c| cutaway::TileCutaway::new(c, Box::new(out.clone())));
    renderer.set_looks(motions, tiles, plan.start());
    if plan.start() == LookKind::Classic {
        tracing::info!(plan = ?plan, "painting classic");
    }
}

/// The event loop, running as the `block_on` ROOT future rather than on a tokio worker — so
/// `tokio::task::block_in_place` here is inert, not a yield point, and does not panic either
/// (that is `current_thread`-only). Pinned by `block_in_place_is_inert_on_the_block_on_thread`.
pub(crate) async fn run_tui(session: TuiSession) -> Result<Option<QuitSignal>> {
    let TuiSession {
        mut scene_rx,
        pack,
        plan,
        motions,
        floor_caps,
        theme,
        config_path,
        desk_cap,
        pets,
        mut deaths_rx,
        socket_path,
        connected,
        log,
        drift,
        first_run,
        audio_cfg,
    } = session;
    let arms = QuitArms::arm();
    let (landing, mut landed) = tokio::sync::mpsc::unbounded_channel();
    // Before the terminal is set up, which a failure past it leaves raw.
    let saves = crate::panels::Saves::spawn(config_path.clone(), landing.clone())?;
    // Asked before raw mode is on: the query takes the terminal's own for
    // its reply.
    let out = FrameOut::new(stdout(), crate::term::query_sync_output());
    let term = setup_terminal(out.clone(), plan, &arms)?;
    let (tell, mut quit) = tokio::sync::oneshot::channel();
    // A task of its own: a terminal that reads no more holds the loop, and the
    // restore after it, in a write for good
    // (https://pubs.opengroup.org/onlinepubs/9799919799/functions/write.html).
    let quitting = tokio::spawn(async move {
        let signal = arms.signalled().await;
        let _ = tell.send(signal);
        // Unix only: elsewhere [`QuitSignal::reraise`] returns, and the loop's
        // own restore would run after this one.
        #[cfg(unix)]
        {
            tokio::time::sleep(crate::EXIT_WAIT).await;
            let _ = unwind_terminal_modes(&mut std::io::sink(), disable_raw_mode);
            signal.reraise();
        }
    });
    let mut renderer = TuiRenderer::new(term, theme, pets, pack);
    paint_plan(&mut renderer, (plan, motions), &out);
    renderer.present_through(out);
    // A LOCAL so EVERY exit (q / Ctrl-C / terminate / error) drops it and joins
    // the device thread it owns.
    let mut audio_ctl = crate::audio::AudioController::new(audio_cfg, saves.clone());
    renderer.set_audio(audio_ctl.handle().clone());
    let mut ui = ui_state::UiState::boot(ui_state::Boot {
        theme,
        first_run,
        config_path: &config_path,
        socket_path,
        log,
        drift,
        look: plan.cutaway().map(|_| plan.start()),
    });
    let boot = scene_rx.borrow().clone();
    renderer.warm(&boot, ui.now());
    let mut cap_sweep = FloorCapacitySweep::new();

    let mut fired = None;
    let result: Result<()> = (async {
        let mut frames = frame_clock(pixtuoid_scene::anim::PAINT_FRAME);
        // Right before input is read: a probe reply landing after this flush
        // reaches the key dispatch as keys.
        #[cfg(unix)]
        crate::term::discard_unread_replies();
        let mut events = EventStream::new();
        let mut snapshot = scene_rx.borrow().clone();
        let mut now = ui.now();
        loop {
            tokio::select! {
                due = frames.tick() => {
                    renderer.due_at(due.into_std());
                    now = ui.now();
                    snapshot = scene_rx.borrow_and_update().clone();
                    let deaths = deaths_rx.borrow_and_update().clone();
                    let at = std::time::Instant::now();
                    let volume_flash = audio_ctl.tick(at);
                    let no_output = audio_ctl.no_output(at);
                    renderer.set_frames(ui.build_frames(now, &snapshot, &deaths, no_output));
                    renderer.set_volume_flash(volume_flash);
                    renderer.render(&snapshot, now)?;

                    if renderer.cached_layout().is_some() {
                        cap_sweep.publish(renderer.seat_extents(), desk_cap, &floor_caps);
                    }
                }
                event = events.next() => match event.context("terminal input closed")?? {
                    Event::Key(k) if should_dispatch_key(k.kind) => {
                        let floor = FloorNav {
                            n_floors: pixtuoid_scene::floor::num_floors(&snapshot),
                            current_floor: renderer.current_floor(),
                            in_transition: renderer.transition().is_some(),
                        };
                        let action =
                            route_key(&mut renderer, (k.code, k.modifiers), ui.modal(), floor);
                        let quit = apply_key_action(
                            action,
                            &mut KeyCtx {
                                ui: &mut ui,
                                host: &mut renderer,
                                audio_ctl: &mut audio_ctl,
                                config_path: &config_path,
                                connected: &connected,
                                snapshot: &snapshot,
                                now,
                                respawn: crate::audio::respawn,
                                saves: &saves,
                                focus: crate::focus::focus_slot,
                                job_tx: &landing,
                                run_job: crate::panels::run_job,
                            },
                        );
                        if quit {
                            break;
                        }
                    }
                    Event::Mouse(m) => handle_mouse_event(
                        m,
                        &mut ui,
                        &mut renderer,
                        ClickCtx {
                            scene: Some(&snapshot),
                            focus: crate::focus::focus_slot,
                            open: crate::open_url,
                        },
                        now,
                    ),
                    // Asked for only where tmux carries the tiles: under
                    // `allow-passthrough on` it drops a hidden pane's
                    // (https://man.openbsd.org/OpenBSD-8.0/tmux.1#allow-passthrough),
                    // and a terminal attached since holds none. It reports the
                    // focus on an attach
                    // (https://github.com/tmux/tmux/blob/3.8a/server-client.c#L454-L470),
                    // and on a window switch with `focus-events on`
                    // (https://github.com/tmux/tmux/blob/3.8a/session.c#L516-L520).
                    Event::FocusGained => renderer.forget_frame(),
                    _ => {}
                },
                Some(arrived) = landed.recv() => crate::panels::land(&mut ui, arrived),
                Ok(signal) = &mut quit => {
                    fired = Some(signal);
                    break;
                }
            }
        }
        Ok(())
    })
    .await;

    renderer.finish_pacing();
    let restored = renderer.restore_terminal();
    quitting.abort();
    run_outcome(result, restored, fired)
}

/// A signal that ended the loop outranks a failed teardown, which a closed
/// terminal causes: the process still dies by the signal (the exit status a
/// supervisor reads) rather than by an error to a dead stderr.
fn run_outcome(
    result: Result<()>,
    teardown: Result<()>,
    fired: Option<QuitSignal>,
) -> Result<Option<QuitSignal>> {
    match (fired, teardown) {
        (Some(signal), Err(e)) => {
            tracing::warn!(error = ?e, "terminal restore failed after a quit signal");
            result.map(|()| Some(signal))
        }
        (_, teardown) => {
            teardown?;
            result.map(|()| fired)
        }
    }
}

/// The TUI loop's frame clock, one tick per `period`. A frame that overran
/// paints at once and the next back on the grid, neither a burst to catch up
/// nor a re-anchor that lets every late wake stretch the rate
/// ([`MissedTickBehavior::Skip`]).
pub fn frame_clock(period: Duration) -> tokio::time::Interval {
    let mut frames = tokio::time::interval(period);
    frames.set_missed_tick_behavior(MissedTickBehavior::Skip);
    frames
}

#[cfg(test)]
mod frame_out_tests {
    use super::{BEGIN_SYNC, END_SYNC, FrameOut};
    use std::io::Write;

    /// A terminal that records each write it gets, and fails once `gone`;
    /// clones share it.
    #[derive(Clone, Default)]
    struct Tty(std::sync::Arc<std::sync::Mutex<Seen>>);

    #[derive(Default)]
    struct Seen {
        writes: Vec<Vec<u8>>,
        /// Every write call, the failed ones too.
        attempts: usize,
        gone: bool,
    }

    impl Tty {
        fn seen(&self) -> std::sync::MutexGuard<'_, Seen> {
            self.0.lock().expect("unpoisoned")
        }
    }

    impl Write for Tty {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            let mut seen = self.seen();
            seen.attempts += 1;
            if seen.gone {
                return Err(std::io::ErrorKind::BrokenPipe.into());
            }
            seen.writes.push(buf.to_vec());
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// A terminal that left: the restore fails, and nothing may write to it
    /// again, or ratatui's Drop `eprintln!`s on the dead stderr and panics.
    /// Unix-only: under `windows-test` the console API takes these commands and
    /// no writer sees a byte (see `teardown_tests`' note).
    #[cfg(unix)]
    #[test]
    fn a_failed_restore_leaves_ratatui_nothing_to_retry_on_drop() {
        use ratatui::{
            Terminal, TerminalOptions, Viewport, backend::CrosstermBackend, layout::Rect,
        };
        let tty = Tty::default();
        let out = FrameOut::new(tty.clone(), false);
        let mut term = Terminal::with_options(
            CrosstermBackend::new(out.clone()),
            TerminalOptions {
                viewport: Viewport::Fixed(Rect::new(0, 0, 4, 4)),
            },
        )
        .expect("a fixed viewport needs no size query");
        term.hide_cursor().expect("hidden");
        tty.seen().gone = true;

        assert!(super::teardown_terminal(&mut term, Some(&out)).is_err());
        let attempts = tty.seen().attempts;
        drop(term);

        assert_eq!(
            tty.seen().attempts,
            attempts,
            "the Drop wrote to the dead terminal"
        );
    }

    #[test]
    fn a_quit_signal_outranks_a_failed_teardown() {
        let signal = crate::runtime::QuitSignal::test();
        let failed = || Err(anyhow::anyhow!("EIO"));
        assert_eq!(
            super::run_outcome(Ok(()), failed(), Some(signal)).expect("the signal wins"),
            Some(signal)
        );
        assert!(super::run_outcome(Ok(()), failed(), None).is_err());
        assert!(super::run_outcome(failed(), Ok(()), None).is_err());
    }

    fn frame(out: &mut FrameOut, parts: &[&[u8]]) -> std::io::Result<()> {
        out.begin();
        for part in parts {
            out.write_all(part).expect("held");
            out.flush().expect("held");
        }
        out.present()
    }

    /// A frame's writes reach the terminal as one, inside a synchronized
    /// update when it has one and bare when not; outside a frame they pass.
    #[test]
    fn a_frame_reaches_the_terminal_in_one_write() {
        for sync in [true, false] {
            let tty = Tty::default();
            let mut out = FrameOut::new(tty.clone(), sync);
            frame(&mut out, &[b"tiles", b"text"]).expect("presented");
            let wrapped = [BEGIN_SYNC, b"tiles", b"text", END_SYNC].concat();
            let bare = b"tilestext".to_vec();
            assert_eq!(tty.seen().writes, vec![if sync { wrapped } else { bare }]);
            out.write_all(b"teardown").expect("passes");
            assert_eq!(
                tty.seen().writes.len(),
                2,
                "outside a frame: straight through"
            );
        }
    }

    /// A frame that draws nothing, or changes no cell, never reaches the terminal
    /// ([`FrameOut::present`] says why): not even the first one after a change.
    /// Unix-only, as `a_failed_restore_leaves_ratatui_nothing_to_retry_on_drop`.
    #[cfg(unix)]
    #[test]
    fn a_frame_that_changes_nothing_is_not_written() {
        use ratatui::{
            Terminal, TerminalOptions, Viewport, backend::CrosstermBackend, layout::Rect,
        };
        for sync in [true, false] {
            let tty = Tty::default();
            let out = FrameOut::new(tty.clone(), sync);
            let mut term = Terminal::with_options(
                CrosstermBackend::new(out.clone()),
                TerminalOptions {
                    viewport: Viewport::Fixed(Rect::new(0, 0, 4, 1)),
                },
            )
            .expect("a fixed viewport needs no size query");
            out.begin();
            out.present().expect("presented");
            assert_eq!(tty.seen().writes.len(), 0, "sync {sync}: nothing drawn");
            let mut writes = |text: &str| {
                out.begin();
                term.draw(|f| f.render_widget(text, f.area()))
                    .expect("drawn");
                out.present().expect("presented");
                std::mem::take(&mut tty.seen().writes).len()
            };
            assert_eq!(writes("a"), 1, "sync {sync}: the first frame");
            assert_eq!(writes("a"), 0, "sync {sync}: nothing changed");
            assert_eq!(writes("b"), 1, "sync {sync}: a change goes out");
            assert_eq!(writes("b"), 0, "sync {sync}: nothing changed since");
        }
    }
}

#[cfg(test)]
mod frame_clock_tests {
    use super::frame_clock;
    use std::time::Duration;
    use tokio::time::{Instant, advance};

    // Whole milliseconds: tokio's timer rounds a deadline up to one.
    const PERIOD: Duration = Duration::from_millis(30);

    /// A render that overran by a non-whole number of periods: the next frame
    /// at once, then back on the start's grid — neither a burst nor a whole
    /// period from the late frame.
    #[tokio::test(start_paused = true)]
    async fn an_overrun_paints_at_once_then_falls_back_on_the_grid() {
        let mut frames = frame_clock(PERIOD);
        let start = Instant::now();
        frames.tick().await;
        advance(PERIOD * 5 / 2).await;
        let late = Instant::now();
        frames.tick().await;
        assert_eq!(Instant::now(), late, "the late frame paints at once");
        frames.tick().await;
        assert_eq!(Instant::now(), start + 3 * PERIOD);
    }
}

#[cfg(test)]
mod capacity_sweep_tests {
    use super::FloorCapacitySweep;
    use pixtuoid_core::state::MAX_FLOORS;
    use tokio::sync::watch;

    fn published() -> (
        watch::Sender<[usize; MAX_FLOORS]>,
        watch::Receiver<[usize; MAX_FLOORS]>,
    ) {
        watch::channel([0; MAX_FLOORS])
    }

    // A 192x80 terminal, i.e. a 192x158 buffer.
    const W: u16 = 192;
    const H: u16 = 158;

    /// A run whose only office is the classic's, `w`×`h`.
    fn classic(w: u16, h: u16) -> super::Offices {
        enum_map::enum_map! {
            pixtuoid_scene::look::LookKind::Classic => Some(pixtuoid_scene::layout::Size { w, h }),
            pixtuoid_scene::look::LookKind::Cutaway => None,
        }
    }

    /// A run that can draw two offices seats each floor at the fewest desks
    /// either holds.
    #[test]
    fn two_offices_seat_each_floor_at_the_fewer_desks() {
        use pixtuoid_scene::look::LookKind;
        let small = pixtuoid_scene::layout::Size { w: W / 2, h: H / 2 };
        let mut offices = classic(W, H);
        offices[LookKind::Cutaway] = Some(small);
        let (caps, held) = published();
        FloorCapacitySweep::new().publish(offices, None, &caps);
        for (i, &got) in held.borrow().iter().enumerate() {
            let seed = pixtuoid_scene::floor::floor_seed(i);
            let want = pixtuoid_scene::floor::floor_capacity(
                pixtuoid_scene::layout::Viewport::full(W, H),
                seed,
            )
            .min(pixtuoid_scene::floor::floor_capacity(
                pixtuoid_scene::layout::Viewport::from(small),
                seed,
            ));
            assert_eq!(got, want, "floor {i}");
        }
    }

    /// A shrunk terminal lowers what the reducer seats against, which
    /// re-seats whoever it displaces.
    #[test]
    fn a_shrunk_terminal_lowers_the_published_capacity() {
        let (caps, held) = published();
        let mut sweep = FloorCapacitySweep::new();
        sweep.publish(classic(W, H), None, &caps);
        let big = held.borrow()[0];
        let small = pixtuoid_scene::floor::floor_capacity(
            pixtuoid_scene::layout::Viewport::full(W / 2, H),
            pixtuoid_scene::floor::floor_seed(0),
        );
        assert!(small < big && small > 0, "premise: {big} → {small}");
        sweep.publish(classic(W / 2, H), None, &caps);
        assert_eq!(held.borrow()[0], small);
    }

    #[test]
    fn a_repeat_frame_serves_the_memo_instead_of_recomputing() {
        let (caps, held) = published();
        let mut sweep = FloorCapacitySweep::new();
        assert!(
            sweep.publish(classic(W, H), None, &caps),
            "first frame computes"
        );
        let published = *held.borrow();
        assert!(
            !sweep.publish(classic(W, H), None, &caps),
            "an unchanged frame must skip the whole MAX_FLOORS layout sweep"
        );
        let after = *held.borrow();
        assert_eq!(
            published, after,
            "the memo hit must publish the same values"
        );
    }

    #[test]
    fn a_resize_or_a_new_cap_recomputes() {
        let (caps, _held) = published();
        let mut sweep = FloorCapacitySweep::new();
        sweep.publish(classic(W, H), None, &caps);
        assert!(
            sweep.publish(classic(W, H - 2), None, &caps),
            "a resize recomputes"
        );
        assert!(
            sweep.publish(classic(W, H - 2), Some(4), &caps),
            "a different desk cap recomputes"
        );
    }

    #[test]
    fn published_capacities_are_the_per_floor_auto_capacity_clamped_by_the_cap() {
        let (caps, held) = published();
        let mut sweep = FloorCapacitySweep::new();
        sweep.publish(classic(W, H), None, &caps);
        for (i, &got) in held.borrow().iter().enumerate() {
            let want = pixtuoid_scene::floor::floor_capacity(
                pixtuoid_scene::layout::Viewport::full(W, H),
                pixtuoid_scene::floor::floor_seed(i),
            );
            assert_eq!(got, want, "floor {i}");
            assert!(want > 0, "floor {i} must seat someone at 192x80");
        }
        let (capped, held) = published();
        let mut sweep = FloorCapacitySweep::new();
        sweep.publish(classic(W, H), Some(3), &capped);
        assert_eq!(
            *held.borrow(),
            [3; MAX_FLOORS],
            "every floor clamped to the cap"
        );
    }
}

#[cfg(test)]
mod teardown_tests {
    use super::unwind_after;
    use std::cell::Cell;

    #[cfg(unix)]
    #[test]
    fn the_unwind_unlinks_every_shared_memory_object() {
        use crate::graphics::shm;
        let name = shm::publish(b"tile", std::time::Instant::now()).expect("published");
        let _ = super::unwind_terminal_modes(&mut Vec::new(), || Ok(()));
        assert_eq!(shm::read_and_unlink(&name, 4), None);
    }

    struct FailingWriter;
    impl std::io::Write for FailingWriter {
        fn write(&mut self, _buf: &[u8]) -> std::io::Result<usize> {
            Err(std::io::Error::other("terminal gone"))
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Err(std::io::Error::other("terminal gone"))
        }
    }

    #[test]
    fn raw_mode_is_disabled_even_when_the_escape_write_fails() {
        let disabled = Cell::new(false);
        let err = unwind_after(&[], &mut FailingWriter, || {
            disabled.set(true);
            Ok(())
        })
        .expect_err("the write failure still propagates");
        assert!(
            disabled.get(),
            "raw mode must be disabled even when the escape-sequence write failed \
             — a `?` there strands the user's shell echo-less: {err:#}"
        );
    }

    /// Unix-only: with crossterm's ANSI flag false — as under `windows-test` (piped stdout,
    /// no console, no `TERM`) — these go to the console API and no writer sees a byte.
    #[cfg(unix)]
    const LEAVE_ALT_SCREEN: &str = "\x1b[?1049l";
    #[cfg(unix)]
    const SHOW_CURSOR: &str = "\x1b[?25h";
    #[cfg(unix)]
    const RESET_BRACKETED_PASTE: &str = "\x1b[?2004l";

    #[cfg(unix)]
    #[test]
    fn the_cursor_is_shown_even_when_leaving_the_alt_screen_fails() {
        struct RefusesTheLeave(Vec<u8>);
        impl std::io::Write for RefusesTheLeave {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                if buf
                    .windows(LEAVE_ALT_SCREEN.len())
                    .any(|w| w == LEAVE_ALT_SCREEN.as_bytes())
                {
                    return Err(std::io::Error::other("leave refused"));
                }
                self.0.extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let mut out = RefusesTheLeave(Vec::new());
        assert!(unwind_after(&[], &mut out, || Ok(())).is_err());
        assert!(
            String::from_utf8_lossy(&out.0).contains(SHOW_CURSOR),
            "every step runs even when an earlier one fails"
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_unwind_writes_the_leave_sequence_into_the_writer_it_is_given() {
        let mut buf: Vec<u8> = Vec::new();
        unwind_after(&[], &mut buf, || Ok(())).unwrap();
        let s = String::from_utf8(buf).unwrap();
        assert!(
            s.contains(LEAVE_ALT_SCREEN),
            "the unwind must reach the writer handed to it, not a fixed stream: {s:?}"
        );
        assert!(
            s.contains(RESET_BRACKETED_PASTE),
            "left set, the user's shell gets its pastes bracketed: {s:?}"
        );
        assert!(
            s.contains(SHOW_CURSOR),
            "release builds abort on panic, so Terminal's Drop never shows the \
             cursor again; the unwind itself must: {s:?}"
        );
    }

    /// Unix-only for the same console-API reason as `LEAVE_ALT_SCREEN` above.
    #[cfg(unix)]
    #[test]
    fn raw_mode_is_disabled_only_after_the_escape_bytes_are_written() {
        struct Recorder<'a>(&'a Cell<bool>);
        impl std::io::Write for Recorder<'_> {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.set(true);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let wrote = Cell::new(false);
        let raw_saw_write = Cell::new(false);
        unwind_after(&[], &mut Recorder(&wrote), || {
            raw_saw_write.set(wrote.get());
            Ok(())
        })
        .unwrap();
        assert!(
            raw_saw_write.get(),
            "DisableMouseCapture must reach the terminal while raw mode is still ON"
        );
    }

    #[cfg(unix)]
    #[test]
    fn our_images_go_before_the_alt_screen_that_holds_them() {
        let prelude = crate::graphics::kitty::unwind_for(65536..=65541, false);
        let mut buf: Vec<u8> = Vec::new();
        unwind_after(&prelude, &mut buf, || Ok(())).unwrap();
        let s = String::from_utf8(buf).unwrap();
        let leave = s.find(LEAVE_ALT_SCREEN).expect("leaves");
        let ahead = [super::END_SYNC, &prelude].concat();
        assert!(
            s.as_bytes().starts_with(&ahead) && ahead.len() <= leave,
            "{s:?}"
        );
    }

    /// Every exit, the panic hook's included, first ends a synchronized
    /// update a cut-short frame may have left open. Unix-only for the same
    /// console-API reason as `LEAVE_ALT_SCREEN` above.
    #[cfg(unix)]
    #[test]
    fn the_unwind_first_ends_a_synchronized_update() {
        let mut buf: Vec<u8> = Vec::new();
        unwind_after(&[], &mut buf, || Ok(())).unwrap();
        assert!(buf.starts_with(super::END_SYNC), "{buf:?}");
    }

    #[test]
    fn the_escape_write_error_outranks_a_later_raw_mode_error() {
        let err = unwind_after(&[], &mut FailingWriter, || {
            Err(std::io::Error::other("raw mode gone"))
        })
        .expect_err("both steps failed");
        assert!(
            err.to_string().contains("terminal gone"),
            "the first failure is reported, got: {err:#}"
        );
    }
}

#[cfg(test)]
mod runtime_model {
    #[test]
    fn block_in_place_is_inert_on_the_block_on_thread() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("multi-thread runtime");
        rt.block_on(async {
            let (tx, rx) = std::sync::mpsc::channel::<u8>();
            tokio::spawn(async move {
                tx.send(1).expect("send");
            });
            let got = tokio::task::block_in_place(|| rx.recv().expect("recv"));
            assert_eq!(
                got, 1,
                "the spawned worker progressed while the loop blocked"
            );
            // Without it: observably identical.
            let (tx2, rx2) = std::sync::mpsc::channel::<u8>();
            tokio::spawn(async move {
                tx2.send(2).expect("send");
            });
            assert_eq!(rx2.recv().expect("recv"), 2);
        });
    }
}

/// Tests for the terminal's own key step, ahead of the shared dispatch.
#[cfg(all(test, debug_assertions))]
mod route_tests {
    use super::KeyAction;
    use crate::tui::tui_renderer::TuiRenderer;
    use pixtuoid_scene::theme;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use std::time::SystemTime;

    /// Pins the `!` the mutation run flagged: dropping it makes the toggle a
    /// no-op that always writes the value already there. A panel that owns
    /// input, and any other key, leave the layer alone.
    #[test]
    fn the_w_key_flips_the_walkable_layer_only_with_no_panel_open() {
        use crate::panels::ModalState;
        use crossterm::event::KeyCode;
        let modal = |help_open| ModalState {
            help_open,
            ..ModalState::closed()
        };
        let pack =
            std::sync::Arc::new(pixtuoid_scene::pack::load_bundled_pack().expect("bundled pack"));
        let mut r = TuiRenderer::new(
            Terminal::new(TestBackend::new(120, 60)).expect("test backend"),
            &theme::NORMAL,
            Vec::new(),
            pack,
        );
        r.render(
            &pixtuoid_core::state::SceneState::uniform(16),
            SystemTime::UNIX_EPOCH,
        )
        .expect("a half-block frame");
        let before = r.debug_walkable();
        assert!(super::toggle_walkable_debug(
            &mut r,
            KeyCode::Char('w'),
            &modal(false)
        ));
        assert_eq!(r.debug_walkable(), !before, "w must FLIP");
        assert!(super::toggle_walkable_debug(
            &mut r,
            KeyCode::Char('w'),
            &modal(false)
        ));
        assert_eq!(r.debug_walkable(), before, "w must flip back");
        for (code, modal) in [
            (KeyCode::Char('w'), modal(true)),
            (KeyCode::Char('x'), modal(false)),
        ] {
            assert!(!super::toggle_walkable_debug(&mut r, code, &modal));
            assert_eq!(r.debug_walkable(), before);
        }
    }

    /// The loop's routing: [`keys::WALKABLE`](crate::panels::keys::WALKABLE)
    /// flips the layer and is swallowed with no panel open; with one open, and
    /// for every other key, the shared dispatch decides.
    #[test]
    fn route_key_reads_w_before_the_shared_dispatch() {
        use crate::panels::{FloorNav, ModalState};
        use crossterm::event::{KeyCode, KeyModifiers};
        let pack =
            std::sync::Arc::new(pixtuoid_scene::pack::load_bundled_pack().expect("bundled pack"));
        let mut r = TuiRenderer::new(
            Terminal::new(TestBackend::new(120, 60)).expect("test backend"),
            &theme::NORMAL,
            Vec::new(),
            pack,
        );
        r.render(
            &pixtuoid_core::state::SceneState::uniform(16),
            SystemTime::UNIX_EPOCH,
        )
        .expect("a half-block frame");
        let floor = FloorNav {
            n_floors: 1,
            current_floor: 0,
            in_transition: false,
        };
        let key = |code| (code, KeyModifiers::NONE);
        let help = ModalState {
            help_open: true,
            ..ModalState::closed()
        };
        assert_eq!(
            super::route_key(&mut r, key(KeyCode::Char('w')), ModalState::closed(), floor),
            KeyAction::None
        );
        assert!(r.debug_walkable(), "w flipped the layer");
        assert_eq!(
            super::route_key(&mut r, key(KeyCode::Char('?')), ModalState::closed(), floor),
            KeyAction::ToggleHelp,
            "other keys reach the shared dispatch"
        );
        assert_eq!(
            super::route_key(&mut r, key(KeyCode::Char('w')), help, floor),
            crate::panels::dispatch_key(KeyCode::Char('w'), KeyModifiers::NONE, help, floor),
            "a panel open sends w on"
        );
        assert!(r.debug_walkable(), "and leaves the layer alone");
    }
}

/// Tests for the APPLIER half of the key path; `dispatch_tests` covers the decoder.
#[cfg(test)]
mod apply_key_action_tests {
    use crate::panels::{KeyAction, KeyCtx, apply_key_action};
    use crate::tui::tui_renderer::TuiRenderer;
    use pixtuoid_scene::theme;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use std::collections::HashSet;
    use std::time::SystemTime;

    /// Stands in for `crate::audio::respawn`, which opens a real output device.
    fn no_respawn(_: &crate::audio::AudioHandle, _: u8) {}

    struct Harness {
        ui: super::ui_state::UiState,
        renderer: TuiRenderer<TestBackend>,
        audio_ctl: crate::audio::AudioController,
        connected: crate::runtime::ConnectedSources,
        snapshot: pixtuoid_core::state::SceneState,
        _tmp: tempfile::TempDir,
        config_path: std::path::PathBuf,
        saves: crate::panels::Saves,
        landing: crate::panels::LandedTx,
        landed: tokio::sync::mpsc::UnboundedReceiver<crate::panels::Landed>,
        run_job: fn(crate::panels::JobInput) -> crate::panels::JobDone,
    }

    impl Harness {
        fn new() -> Self {
            let tmp = tempfile::tempdir().expect("tempdir");
            let config_path = tmp.path().join("config.toml");
            let (landing, landed) = tokio::sync::mpsc::unbounded_channel();
            let saves = crate::panels::Saves::spawn(config_path.clone(), landing.clone())
                .expect("a save thread");
            Self {
                ui: super::ui_state::UiState::new(
                    &theme::NORMAL,
                    crate::panels::welcome::WelcomeUi::from_detected(&[]),
                    tmp.path().join("sock"),
                    None,
                    crate::doctor::DriftSeen::default(),
                ),
                renderer: TuiRenderer::new(
                    Terminal::new(TestBackend::new(80, 24)).expect("test backend"),
                    &theme::NORMAL,
                    Vec::new(),
                    std::sync::Arc::new(
                        pixtuoid_scene::pack::load_bundled_pack().expect("bundled pack"),
                    ),
                ),
                // UNMUTED, because a MUTED controller hides pause (`set_paused` ORs the
                // mute flag in).
                audio_ctl: crate::audio::AudioController::new_with(
                    crate::config::AudioConfig {
                        muted: false,
                        volume: 100,
                    },
                    saves.clone(),
                    no_respawn,
                ),
                connected: crate::runtime::ConnectedSources::new(HashSet::new()),
                snapshot: pixtuoid_core::state::SceneState::uniform(4),
                _tmp: tmp,
                config_path,
                saves,
                landing,
                landed,
                run_job: crate::panels::noted::gated_job,
            }
        }

        /// Register `n` agents so the dashboard has rows to move through.
        fn seed_agents(&mut self, n: usize) {
            use pixtuoid_core::source::{AgentEvent, Transport};
            let mut r = pixtuoid_core::Reducer::new();
            for i in 0..n {
                let path = format!("/p/agent-{i}.jsonl");
                r.apply(
                    &mut self.snapshot,
                    AgentEvent::SessionStart {
                        agent_id: pixtuoid_core::AgentId::from_transcript_path(&path),
                        source: "claude-code".into(),
                        session_id: path.clone(),
                        cwd: std::path::PathBuf::from("/repo"),
                        parent_id: None,
                    },
                    SystemTime::UNIX_EPOCH,
                    Transport::Jsonl,
                );
            }
        }

        fn apply(&mut self, action: KeyAction) -> bool {
            apply_key_action(
                action,
                &mut KeyCtx {
                    ui: &mut self.ui,
                    host: &mut self.renderer,
                    audio_ctl: &mut self.audio_ctl,
                    config_path: &self.config_path,
                    connected: &self.connected,
                    snapshot: &self.snapshot,
                    now: SystemTime::UNIX_EPOCH,
                    respawn: no_respawn,
                    saves: &self.saves,
                    focus: crate::panels::noted::focus,
                    job_tx: &self.landing,
                    run_job: self.run_job,
                },
            )
        }

        /// Take in what lands next, a job or a save, as the loop's arm does.
        fn settle(&mut self) {
            let deadline = std::time::Instant::now() + crate::panels::noted::SETTLES_WITHIN;
            loop {
                match self.landed.try_recv() {
                    Ok(arrived) => return crate::panels::land(&mut self.ui, arrived),
                    Err(tokio::sync::mpsc::error::TryRecvError::Empty)
                        if std::time::Instant::now() < deadline =>
                    {
                        std::thread::sleep(crate::panels::noted::POLL);
                    }
                    Err(e) => panic!("nothing landed: {e}"),
                }
            }
        }

        /// Let the job [`crate::panels::noted::gated_job`] holds end, a
        /// failure when `fails`.
        fn open_gate(&self, fails: bool) {
            crate::panels::noted::open_gate(&self.config_path, fails);
        }
    }

    impl Harness {
        /// The frame the loop paints next, a line of text per row.
        fn frame(&mut self) -> String {
            let now = SystemTime::UNIX_EPOCH;
            let frames = self.ui.build_frames(now, &self.snapshot, &[], false);
            self.renderer.set_frames(frames);
            self.renderer.render(&self.snapshot, now).expect("render");
            crate::tui::tui_renderer::harness::frame_text(self.renderer.frame_buffer())
        }

        /// The footer row of [`Self::frame`].
        fn footer(&mut self) -> String {
            self.frame().lines().last().unwrap_or_default().to_owned()
        }

        /// The Sources panel open on rows no machine's CLIs decide, those of
        /// `connected` connected, on `source_id`'s row.
        fn sources_on(&mut self, source_id: &str, connected: &[&str]) {
            self.ui
                .open_connection(crate::panels::noted::rows(|id| connected.contains(&id)));
            self.ui.select_connection_source(source_id);
        }

        /// [`Self::sources_on`] `source_id`'s row, connected and its install
        /// broken.
        fn sources_broken_on(&mut self, source_id: &str) {
            self.sources_on(source_id, &[source_id]);
            let selected = self.ui.connection.selected;
            self.ui.connection.rows[selected].health = Some(crate::sources::Health::Broken {
                summary: "install broken: x".into(),
                repair: crate::install::verify::Repair::Reconnect,
            });
        }

        /// Onboarding open on `welcome`, as a first run shows it.
        fn onboarding(welcome: crate::panels::welcome::WelcomeUi) -> Self {
            let mut h = Self::new();
            h.ui = super::ui_state::UiState::new(
                &theme::NORMAL,
                welcome,
                h._tmp.path().join("sock"),
                None,
                crate::doctor::DriftSeen::default(),
            );
            h
        }
    }

    #[test]
    fn skipping_onboarding_writes_nothing() {
        let mut h = Harness::onboarding(crate::panels::welcome::WelcomeUi::from_ids(&["codex"]));
        assert!(h.ui.onboarding_open());
        h.apply(KeyAction::OnboardingSkip);
        assert!(!h.ui.onboarding_open());
        assert!(!h.config_path.exists(), "skip must not touch the config");
        assert!(!h.connected.is_connected("codex"));
    }

    /// Enter before the card has shown its rows only shows them, so it never
    /// connects a CLI the card has not named; the next Enter connects them.
    #[test]
    fn enter_shows_the_onboardings_rows_before_it_connects_them() {
        let mut h = Harness::onboarding(crate::panels::welcome::WelcomeUi::from_ids(&["codex"]));
        h.apply(KeyAction::OnboardingConfirm);
        assert!(
            h.ui.running_job.is_none(),
            "Enter connected a row the card had not shown"
        );
        let card = h.frame();
        assert!(
            card.contains(name("codex")) && card.contains("enter connect"),
            "{card}"
        );

        h.apply(KeyAction::OnboardingConfirm);
        assert!(h.ui.running_job.is_some(), "the rows it shows connect");
        h.open_gate(false);
        h.settle();
    }

    #[test]
    fn confirming_onboarding_connects_the_checked_rows_and_opens_their_gate() {
        // A flag-only row: connecting a target-bearing source would install into the
        // real CLI config.
        let mut h = Harness::onboarding(crate::panels::welcome::WelcomeUi {
            rows: vec![crate::panels::welcome::WelcomeRow {
                source_id: "copilot",
                label_prefix: "cp",
                display_name: "Copilot".into(),
                checked: true,
            }],
            selected: 0,
        });
        h.run_job = crate::panels::run_job;
        h.ui.show_onboarding_rows();
        h.apply(KeyAction::OnboardingConfirm);
        h.settle();
        assert!(!h.ui.onboarding_open());
        assert!(h.connected.is_connected("copilot"));
        let cfg = crate::config::load(&h.config_path, &mut Vec::new());
        assert_eq!(cfg.sources, [("copilot".to_string(), true)].into());
    }

    /// A connect that still asks a step opens the Sources panel on it: running
    /// dsh sessions load the plugin only once they restart.
    #[test]
    fn confirming_onboarding_shows_the_step_a_connect_still_asks() {
        let home = tempfile::tempdir().expect("tempdir");
        let hook = std::env::current_exe().expect("an existing file to embed");
        temp_env::with_vars(
            [
                ("DSH_HOME", Some(home.path().as_os_str())),
                ("PIXTUOID_HOOK", Some(hook.as_os_str())),
            ],
            || {
                let mut h =
                    Harness::onboarding(crate::panels::welcome::WelcomeUi::from_ids(&["dsh"]));
                h.run_job = crate::panels::run_job;
                h.ui.show_onboarding_rows();
                h.apply(KeyAction::OnboardingConfirm);
                h.settle();
                assert!(h.connected.is_connected("dsh"));
                let step = crate::install::target::DSH.step().expect("declared");
                let connected = format!("\u{2713} {} connected", name("dsh"));
                assert_eq!(
                    h.ui.connection.last_result,
                    Some(format!("{connected} \u{b7} {step}"))
                );
                let frame = h.frame();
                assert!(frame.contains("Sources"), "{frame}");
                assert!(frame.contains(&connected), "{frame}");
            },
        );
    }

    fn name(source_id: &str) -> &'static str {
        pixtuoid_core::source::display_name(source_id).expect("a registered source")
    }

    /// A Sources connect leaves the loop at once: while it runs, its row reads
    /// as connecting, another change is refused and a quit still applies; once
    /// it ends, its line lands on the rows rebuilt after it.
    #[test]
    fn a_connect_runs_off_the_loop_and_lands_when_it_ends() {
        let mut h = Harness::new();
        h.sources_on("codex", &[]);
        assert!(!h.apply(KeyAction::ConnectionToggle));
        assert!(h.ui.running_job.is_some(), "the change runs");
        assert_eq!(h.ui.connection.last_result, None, "nothing has landed");
        let frame = h.frame();
        assert!(frame.contains("\u{2026} connecting"), "{frame}");
        assert!(frame.contains("connecting \u{2026}"), "its detail: {frame}");

        h.ui.select_connection_source("kimi");
        h.apply(KeyAction::ConnectionToggle);
        assert_eq!(
            h.ui.connection.last_result,
            Some(format!(
                "{}: still connecting \u{2014} one change at a time",
                name("codex")
            ))
        );
        assert!(h.apply(KeyAction::Quit), "a quit applies while it runs");

        h.open_gate(false);
        h.settle();
        assert_eq!(h.ui.running_job, None);
        assert_eq!(
            h.ui.connection.last_result,
            Some(format!("\u{2713} {} connected", name("codex")))
        );
        let codex = h.ui.connection.rows.iter().find(|r| r.source_id == "codex");
        assert!(
            codex.is_some_and(|r| r.state == crate::sources::ConnState::Connected),
            "the rows are the change's"
        );
    }

    /// A confirmed disconnect leaves the loop as a connect does, its row
    /// reading as disconnecting until it lands.
    #[test]
    fn a_disconnect_runs_off_the_loop_and_lands_when_it_ends() {
        use pixtuoid_core::remote::{Changed, Outcome};
        let mut h = Harness::new();
        h.sources_on("codex", &["codex", "kimi"]);
        h.apply(KeyAction::ConnectionToggle);
        h.apply(KeyAction::ConnectionConfirm);
        let frame = h.frame();
        assert!(frame.contains("\u{2026} disconnecting"), "{frame}");
        // A second disconnect is refused before it asks.
        h.ui.select_connection_source("kimi");
        h.apply(KeyAction::ConnectionToggle);
        assert_eq!(h.ui.connection.confirm, None);
        assert_eq!(
            h.ui.connection.last_result,
            Some(format!(
                "{}: still disconnecting \u{2014} one change at a time",
                name("codex")
            ))
        );

        h.open_gate(false);
        h.settle();
        let gone = Changed::new("codex", false, Outcome::Disconnected, false, None, None);
        assert_eq!(h.ui.connection.last_result, Some(gone.line(name("codex"))));
        let codex = h.ui.connection.rows.iter().find(|r| r.source_id == "codex");
        assert!(codex.is_some_and(|r| r.state == crate::sources::ConnState::Disconnected));
    }

    /// A broken row names its reconnect, which runs off the loop at one press,
    /// asking nothing, as a connect does.
    #[test]
    fn a_broken_row_reconnects_at_one_press() {
        let mut h = Harness::new();
        h.sources_broken_on("codex");
        let frame = h.frame();
        assert!(
            frame.contains("\u{26a0} install broken: x \u{2014} press r to reconnect"),
            "{frame}"
        );
        h.apply(KeyAction::ConnectionReconnect);
        assert_eq!(h.ui.connection.confirm, None);
        let frame = h.frame();
        assert!(frame.contains("connecting \u{2026}"), "{frame}");
        h.open_gate(false);
        h.settle();
        assert_eq!(
            h.ui.connection.last_result,
            Some(format!("\u{2713} {} connected", name("codex")))
        );
    }

    #[test]
    fn a_failed_reconnect_says_why() {
        let mut h = Harness::new();
        h.sources_broken_on("codex");
        h.apply(KeyAction::ConnectionReconnect);
        h.open_gate(true);
        h.settle();
        assert_eq!(
            h.ui.connection.last_result,
            Some(format!(
                "{}: connect failed \u{2014} the gate said so",
                name("codex")
            ))
        );
    }

    /// A reconnect can fail for good (no shim left to bake), so the toggle of a
    /// broken row still disconnects it.
    #[test]
    fn a_broken_rows_toggle_still_asks_to_disconnect() {
        let mut h = Harness::new();
        h.sources_broken_on("codex");
        h.apply(KeyAction::ConnectionToggle);
        assert_eq!(h.ui.connection.confirm, Some(h.ui.connection.selected));
        assert_eq!(h.ui.running_job, None);
    }

    /// No key or device connects a CLI this machine lacks.
    #[test]
    fn a_reconnect_of_a_missing_cli_is_its_hint() {
        let mut h = Harness::new();
        h.sources_broken_on("codex");
        let selected = h.ui.connection.selected;
        let row = &mut h.ui.connection.rows[selected];
        row.state = crate::sources::ConnState::NoCli { connected: true };
        let hint = crate::panels::connection::no_action_hint(row);
        h.apply(KeyAction::ConnectionReconnect);
        assert_eq!(h.ui.connection.last_result, Some(hint));
        assert_eq!(h.ui.running_job, None);
    }

    /// A quit lets a running job end, a killed CLI's rollback included,
    /// before the process goes.
    #[test]
    fn a_quit_waits_for_a_running_change_to_end() {
        let mut h = Harness::new();
        h.sources_on("codex", &[]);
        h.apply(KeyAction::ConnectionToggle);
        let config = h.config_path.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(100));
            crate::panels::noted::open_gate(&config, false);
        });
        crate::panels::join_off_loop_threads();
        assert!(h.landed.try_recv().is_ok(), "the wait ended before the job");
    }

    /// The panel opens at once on rows no probe has read, and reads them off
    /// the loop: until they land, a change waits its turn.
    #[test]
    fn the_sources_panel_opens_at_once_and_reads_its_rows_off_the_loop() {
        let mut h = Harness::new();
        h.apply(KeyAction::ToggleConnection);
        assert!(h.ui.connection.open && h.ui.connection.rows.len() > 1);
        assert!(
            h.ui.connection.rows.iter().all(|r| r.config_path.is_none()),
            "the placeholders read no file"
        );
        assert_eq!(h.ui.running_job, Some(crate::panels::PanelJob::Refresh));
        h.apply(KeyAction::ConnectionToggle);
        assert_eq!(
            h.ui.connection.last_result.as_deref(),
            Some("still reading the sources \u{2014} try again in a moment")
        );
        h.open_gate(false);
        h.settle();
        assert_eq!(h.ui.running_job, None);
        assert_eq!(
            h.ui.connection.last_result, None,
            "its refusal ended with it"
        );
        assert_eq!(
            h.ui.connection.rows.len(),
            crate::panels::noted::rows(|_| false).len()
        );
    }

    /// A landing job ends the refusal it caused, and only that: a no-CLI
    /// row's hint, shown while the open's refresh runs, stays.
    #[test]
    fn a_landing_job_keeps_a_line_it_did_not_cause() {
        let mut h = Harness::new();
        h.apply(KeyAction::ToggleConnection);
        let selected = h.ui.connection.selected;
        let row = &mut h.ui.connection.rows[selected];
        row.state = crate::sources::ConnState::NoCli { connected: false };
        let hint = crate::panels::connection::no_action_hint(row);
        h.apply(KeyAction::ConnectionToggle);
        assert_eq!(h.ui.connection.last_result.as_ref(), Some(&hint));
        h.open_gate(false);
        h.settle();
        assert_eq!(
            h.ui.connection.last_result,
            Some(hint),
            "the refresh took the hint"
        );
    }

    /// The onboarding's connects leave the loop too: its card stays and says
    /// they run; Esc hides it while they go on, and once they end their
    /// failures surface on the Sources panel.
    #[test]
    fn onboarding_stays_live_while_it_connects() {
        let mut h = Harness::onboarding(crate::panels::welcome::WelcomeUi::from_ids(&[
            "codex", "kimi",
        ]));
        h.ui.show_onboarding_rows();
        h.apply(KeyAction::OnboardingConfirm);
        assert!(h.ui.onboarding_open() && h.ui.modal().onboarding_busy);
        let frame = h.frame();
        assert!(frame.contains("connecting \u{2026}"), "{frame}");

        h.apply(KeyAction::OnboardingSkip);
        assert!(!h.ui.onboarding_open(), "Esc hides the card");
        assert!(h.ui.running_job.is_some(), "and the connects go on");

        h.open_gate(true);
        h.settle();
        assert!(h.ui.connection.open, "a failure opens the panel");
        assert_eq!(
            h.ui.connection.rows[h.ui.connection.selected].source_id, "codex",
            "on the first failed row"
        );
        let line = h.ui.connection.last_result.clone().unwrap_or_default();
        for id in ["codex", "kimi"] {
            assert!(
                line.contains(&format!("{}: connect failed", name(id))),
                "{line}"
            );
        }
    }

    /// A change that fails once its panel has closed opens it again on its
    /// row, so the failure is not lost.
    #[test]
    fn a_failure_that_lands_on_a_closed_panel_reopens_it() {
        let mut h = Harness::new();
        h.sources_on("kimi", &[]);
        h.apply(KeyAction::ConnectionToggle);
        h.apply(KeyAction::ConnectionClose);
        h.open_gate(true);
        h.settle();
        assert!(h.ui.connection.open);
        assert_eq!(
            h.ui.connection.rows[h.ui.connection.selected].source_id,
            "kimi"
        );
        let line = h.ui.connection.last_result.clone().unwrap_or_default();
        assert!(
            line.starts_with(&format!("{}: connect failed", name("kimi"))),
            "{line}"
        );

        // A retry from the failed row: the failure gives way to its progress.
        h.apply(KeyAction::ConnectionToggle);
        assert_eq!(h.ui.connection.last_result, None);
        let frame = h.frame();
        assert!(frame.contains("connecting \u{2026}"), "{frame}");
    }

    /// A choice the config refuses still shows this run, and the footer says it
    /// reverts at the next launch until a later save of it is written.
    #[test]
    fn a_refused_save_shows_in_the_footer_until_one_is_written() {
        let mut h = Harness::new();
        std::fs::write(&h.config_path, "not = [valid").unwrap();
        h.apply(KeyAction::OpenAppearance);
        h.apply(KeyAction::ThemePreview(1));
        h.apply(KeyAction::AppearanceCommit);
        h.settle();
        let footer = h.footer();
        assert!(
            footer.contains("appearance not saved \u{2014} reverts at the next launch (see log)"),
            "{footer}"
        );
        h.apply(KeyAction::ToggleAudioMute);
        h.settle();
        let footer = h.footer();
        assert!(footer.contains("appearance, mute not saved"), "{footer}");

        std::fs::write(&h.config_path, "").unwrap();
        h.apply(KeyAction::OpenAppearance);
        h.apply(KeyAction::AppearanceCommit);
        h.settle();
        let footer = h.footer();
        assert!(
            footer.contains("mute not saved") && !footer.contains("appearance"),
            "{footer}"
        );
        h.apply(KeyAction::ToggleAudioMute);
        h.settle();
        let footer = h.footer();
        assert!(!footer.contains("not saved"), "{footer}");
    }

    /// A volume nudge saves once its readout fades, in the frame's audio step,
    /// and a refusal there reaches the footer too.
    #[test]
    fn a_refused_volume_save_shows_in_the_footer() {
        let mut h = Harness::new();
        std::fs::write(&h.config_path, "not = [valid").unwrap();
        h.apply(KeyAction::AdjustVolume(false));
        let faded = std::time::Instant::now()
            + std::time::Duration::from_millis(crate::audio::FLASH_MS as u64 + 50);
        assert_eq!(h.audio_ctl.tick(faded), None, "the readout has faded");
        h.settle();
        let footer = h.footer();
        assert!(footer.contains("volume not saved"), "{footer}");
    }

    /// A save the config's disk holds up leaves the loop live: the commit, the
    /// mute key and the volume's flush each return at once, and what they
    /// saved is written once the disk answers.
    #[cfg(unix)]
    #[test]
    fn a_save_on_a_stalled_config_leaves_the_loop_live() {
        /// What a save is called, and the keys that make it.
        type Saving = (&'static str, fn(&mut Harness));
        let saves: [Saving; 3] = [
            ("the commit", |h| {
                h.apply(KeyAction::OpenAppearance);
                h.apply(KeyAction::AppearanceCommit);
            }),
            ("the mute key", |h| {
                h.apply(KeyAction::ToggleAudioMute);
            }),
            ("the volume's flush", |h| {
                h.apply(KeyAction::AdjustVolume(false));
                let faded = std::time::Duration::from_millis(crate::audio::FLASH_MS as u64 + 50);
                h.audio_ctl.tick(std::time::Instant::now() + faded);
            }),
        ];
        // A loop action's own work takes milliseconds; one that waits on the disk,
        // even for a bound, takes it from the loop.
        const RETURNS_WITHIN: std::time::Duration = std::time::Duration::from_secs(2);
        for (save, make) in saves {
            let mut h = Harness::new();
            let stall = crate::panels::noted::stall(&h.config_path);
            let started = std::time::Instant::now();
            make(&mut h);
            let took = started.elapsed();
            assert!(
                stall.holds() && took < RETURNS_WITHIN,
                "the loop waited on a stalled save: {save} took {took:?}"
            );
            stall.release();
            h.settle();
            let footer = h.footer();
            assert!(!footer.contains("not saved"), "{save}: {footer}");
        }
    }

    /// The version popup is on the frame after
    /// [`keys::VERSION`](crate::panels::keys::VERSION) and off the one after
    /// its dismissal, the office's clock held or not.
    #[test]
    fn the_popup_shows_and_goes_with_its_key() {
        for paused in [false, true] {
            let mut h = Harness::new();
            if paused {
                h.apply(KeyAction::TogglePause);
            }
            for (key, open) in [
                (KeyAction::OpenVersionPopup, true),
                (KeyAction::DismissVersionPopup, false),
            ] {
                assert!(!h.apply(key));
                assert_eq!(h.ui.modal().version_popup_open, open);
                assert_eq!(
                    h.frame().contains("Enter to close"),
                    open,
                    "{key:?}, paused: {paused}"
                );
            }
        }
    }

    /// The highest-blast-radius pair: `Quit` must be the ONLY action that ends
    /// the loop. A mutant returning a constant makes every keypress quit (or
    /// makes [`keys::QUIT`](crate::panels::keys::QUIT) inert), and nothing else
    /// in the suite would notice.
    #[test]
    fn only_quit_returns_true() {
        let mut h = Harness::new();
        assert!(h.apply(KeyAction::Quit), "Quit must end the loop");
        for action in [
            KeyAction::None,
            KeyAction::TogglePause,
            KeyAction::ToggleHelp,
            KeyAction::CloseHelp,
            KeyAction::DismissVersionPopup,
            KeyAction::OpenVersionPopup,
            KeyAction::OpenAppearance,
            KeyAction::ToggleDashboard,
            KeyAction::DashboardClose,
            KeyAction::ConnectionClose,
        ] {
            assert!(
                !h.apply(action),
                "only Quit may end the loop, but {action:?} did"
            );
        }
    }

    /// `set_paused` must read `paused()` AFTER the toggle. Asserting only
    /// `ui.paused()` is NOT enough — that survives swapping the two statements,
    /// because the UI flag flips either way. The audio handle is what goes out
    /// of sync, so assert THAT: pausing must mute, unpausing must unmute.
    #[test]
    fn toggle_pause_drives_the_audio_handle_in_step_with_the_ui() {
        let mut h = Harness::new();
        assert!(!h.ui.paused());
        assert!(
            !h.audio_ctl.handle().is_muted(),
            "harness precondition: the controller starts unmuted"
        );

        h.apply(KeyAction::TogglePause);
        assert!(h.ui.paused(), "p must pause the UI");
        assert!(
            h.audio_ctl.handle().is_muted(),
            "p must mute audio in the SAME apply — a set_paused read before the \
             toggle leaves the handle a step behind"
        );

        h.apply(KeyAction::TogglePause);
        assert!(!h.ui.paused(), "p again must unpause the UI");
        assert!(
            !h.audio_ctl.handle().is_muted(),
            "unpause must unmute in the same apply"
        );
    }

    /// Under a pause a floor key lands by the next frame: the slide runs on
    /// the clock the pause holds.
    #[test]
    fn under_a_pause_a_floor_key_lands_at_once() {
        for paused in [false, true] {
            let mut h = Harness::new();
            h.seed_agents(5);
            h.frame();
            if paused {
                h.apply(KeyAction::TogglePause);
            }
            h.apply(KeyAction::NavigateFloor(1));
            h.frame();
            assert_eq!(h.renderer.current_floor(), usize::from(paused));
        }
    }

    /// A paused office stands still as a hung one would, so the footer's pause
    /// hint says what the key does next.
    #[test]
    fn a_paused_offices_footer_no_longer_offers_to_pause() {
        let mut h = Harness::new();
        let running = h.footer();
        assert!(running.contains("[p]ause"), "{running}");

        h.apply(KeyAction::TogglePause);
        let paused = h.footer();
        assert!(
            paused.contains("[p]") && !paused.contains("[p]ause"),
            "the way back, not a second pause: {paused}"
        );

        h.apply(KeyAction::TogglePause);
        assert_eq!(h.footer(), running);
    }

    /// `delete -` on either `-1` makes Up behave as Down. The panels are
    /// independent, so both pairs need pinning — and each needs at least two
    /// rows, or the move is a no-op in both directions and the assertion is
    /// vacuous.
    #[test]
    fn dashboard_and_connection_up_move_opposite_to_down() {
        let mut h = Harness::new();
        h.seed_agents(3);

        h.apply(KeyAction::ToggleDashboard);
        let start = h.ui.dashboard.selected;
        h.apply(KeyAction::DashboardDown);
        let after_down = h.ui.dashboard.selected;
        assert_ne!(after_down, start, "precondition: Down actually moves");
        h.apply(KeyAction::DashboardUp);
        // Must return to `start`, not merely DIFFER from `after_down` — with the
        // `-1` deleted, Up moves further DOWN, which also differs.
        assert_eq!(
            h.ui.dashboard.selected, start,
            "DashboardUp must undo DashboardDown, not advance further"
        );

        h.apply(KeyAction::ToggleConnection);
        assert!(
            h.ui.connection.rows.len() > 1,
            "precondition: the Sources panel lists the registry, so it has rows"
        );
        let start = h.ui.connection.selected;
        h.apply(KeyAction::ConnectionDown);
        let after_down = h.ui.connection.selected;
        assert_ne!(after_down, start, "precondition: Down actually moves");
        h.apply(KeyAction::ConnectionUp);
        assert_eq!(
            h.ui.connection.selected, start,
            "ConnectionUp must undo ConnectionDown, not advance further"
        );
    }

    /// The focus key focuses the agent on the selected dashboard row, and only
    /// that one.
    #[test]
    fn the_focus_key_focuses_the_selected_rows_agent() {
        let mut h = Harness::new();
        h.seed_agents(3);
        h.apply(KeyAction::ToggleDashboard);
        let first = h.ui.dashboard.selected;
        h.apply(KeyAction::DashboardDown);
        let chosen = h.ui.dashboard.selected.expect("a selected row");
        assert_ne!(Some(chosen), first, "premise: the row is not the first one");
        crate::panels::noted::take_focused();
        h.apply(KeyAction::DashboardFocus);
        assert_eq!(crate::panels::noted::take_focused(), [chosen]);
    }

    /// A commit persists the theme it showed, and no look where the picker
    /// had no look row; a cancel restores the last COMMITTED theme, not
    /// merely the previewed one.
    #[test]
    fn a_commit_persists_and_a_cancel_restores_the_saved_theme() {
        let mut h = Harness::new();
        h.apply(KeyAction::OpenAppearance);
        h.apply(KeyAction::ThemePreview(1));
        h.apply(KeyAction::AppearanceCommit);
        h.settle();
        let saved = std::fs::read_to_string(&h.config_path).expect("config written");
        assert!(
            saved.contains(theme::ALL_THEMES[1].name),
            "commit must persist the theme: {saved:?}"
        );
        assert!(!saved.contains("look"), "no look row, no look: {saved:?}");

        h.apply(KeyAction::OpenAppearance);
        h.apply(KeyAction::ThemePreview(3));
        h.apply(KeyAction::AppearanceCancel);
        assert_eq!(
            h.ui.saved.theme, 1,
            "cancel must restore the COMMITTED theme, not the preview"
        );
    }
}

#[cfg(test)]
mod key_event_tests {
    #[test]
    fn only_press_events_dispatch() {
        use crossterm::event::KeyEventKind;
        assert!(super::should_dispatch_key(KeyEventKind::Press));
        assert!(!super::should_dispatch_key(KeyEventKind::Release));
        assert!(!super::should_dispatch_key(KeyEventKind::Repeat));
    }
}
