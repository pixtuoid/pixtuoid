//! The async runtime glue: on [`super::on_runtime`]'s runtime, boots
//! [`super::pipeline`] and drives either the TUI or the headless summary loop
//! until a quit signal ([`super::QuitArms`]) or, headless, until the summary's
//! reader leaves.
//!
//! Only a test that runs the binary reaches `run` and `run_async` (a real tokio
//! runtime + `block_on` + the quit arms + socket bind), so they stay a shell: a
//! DECISION lives in a sibling, as the connection gate does in [`super::gate`],
//! or behind an injected seam tested here, as the headless loop's signal and
//! stdout are.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use anyhow::Result;
use pixtuoid_core::source::DynSource;
use pixtuoid_core::source::antigravity::AntigravitySource;
use pixtuoid_core::source::claude_code::ClaudeCodeSource;
use pixtuoid_core::source::codex::CodexSource;
use pixtuoid_core::source::copilot::CopilotSource;
use pixtuoid_core::source::daemon::{self, PresenceMsg};
use pixtuoid_core::source::grok::GrokSource;
use pixtuoid_core::source::hook::HookRouter;
use pixtuoid_core::source::omp::OmpSource;
use pixtuoid_core::state::MAX_FLOORS;
use pixtuoid_core::{Reducer, SceneState, TaggedReceiver};
use tokio::sync::mpsc;

use super::gate;
use super::pipeline::{HeadlessLog, SceneSink};
use super::today::{DayCount, TodaySaver};
use super::{ConnectedSources, QuitArms, QuitSignal, RunConfig, resolve_boot_caps};

/// Boot the TUI (unless headless) and drive the source pipeline until it exits;
/// the quit signal that ended it, for the caller to re-raise.
///
/// # Errors
///
/// If the sprite pack fails to load, the tokio runtime cannot be built, or the headless loop or TUI session fails.
pub(crate) fn run(cfg: RunConfig) -> Result<Option<QuitSignal>> {
    // Before tokio and the boot caps: the query reads the terminal while no
    // other thread does, and once the cutaway paints, the boot seed is the
    // plan's geometry.
    let tui = if cfg.headless {
        None
    } else {
        Some(boot_tui(&cfg)?)
    };
    super::on_runtime(|rt| rt.block_on(run_async(cfg, tui)))?
}

/// The TUI's pack, the plan for painting it, and how its office moves in
/// each look.
type Boot = (
    Arc<pixtuoid_scene::pack::OfficeArt>,
    crate::graphics::Plan,
    enum_map::EnumMap<pixtuoid_scene::look::LookKind, pixtuoid_scene::anim::Motion>,
);

/// Load the pack, whose densest art the plan fits, plan, and pick the motion
/// each look affords on it unless the config names one.
fn boot_tui(cfg: &RunConfig) -> Result<Boot> {
    let pack = Arc::new(pixtuoid_scene::pack::load_bundled_pack()?);
    let plan = crate::graphics::plan_this_terminal(cfg.look, pack.max_density_variant(), true);
    tracing::info!(look = ?cfg.look, plan = ?plan, "graphics plan");
    let link = crate::graphics::Link::of_env();
    let motions = enum_map::EnumMap::from_fn(|look| cfg.motion.or(plan.motion(look, link)));
    tracing::info!(mode = ?cfg.motion, motions = ?motions, "motion");
    Ok((pack, plan, motions))
}

async fn run_async(cfg: RunConfig, tui: Option<Boot>) -> Result<Option<QuitSignal>> {
    let RunConfig {
        socket,
        desk_cap,
        headless: _,
        config_path,
        theme,
        pets,
        connected,
        log,
        drift,
        first_run,
        audio,
        look: _,
        motion: _,
        floating: _,
    } = cfg;
    // Audio owns no state here: `run_tui` builds the AudioController, which owns
    // the device thread and tears it down on Drop at any exit.
    let connected = ConnectedSources::new(connected);
    let socket_path = socket.unwrap_or_else(ClaudeCodeSource::default_socket_path);
    // The terminal-size query is passed in, so a test needs no terminal.
    let boot_caps = resolve_boot_caps(
        desk_cap,
        tui.as_ref().map(|(_, plan, _)| *plan),
        crate::graphics::terminal_cells,
    );
    // The shared spine — ONE authority with `floating::run`. The tasks live on
    // this fn's runtime.
    match tui {
        None => {
            let (sink, log) = SceneSink::transitions(super::TRANSITION_LOG_CAPACITY);
            let pipeline = super::pipeline::spawn_pipeline(socket_path, connected, boot_caps, sink);
            headless_loop(log, pipeline.deaths_rx).await
        }
        Some((pack, plan, motions)) => {
            let (sink, scene_rx) = SceneSink::latest(boot_caps);
            let super::pipeline::Pipeline {
                deaths_rx,
                floor_caps,
            } = super::pipeline::spawn_pipeline(
                socket_path.clone(),
                connected.clone(),
                boot_caps,
                sink,
            );
            crate::tui::run_tui(crate::tui::TuiSession {
                scene_rx,
                pack,
                plan,
                motions,
                floor_caps,
                theme,
                config_path,
                desk_cap,
                pets,
                deaths_rx,
                socket_path,
                connected,
                log,
                drift,
                first_run,
                audio_cfg: audio,
            })
            .await
        }
    }
}

/// Build the source set [`spawn_pipeline`](super::pipeline::spawn_pipeline)
/// spawns — the ONE place that set is constructed. Hook-only sources + the
/// daemon (OpenClaw) are absent by design — they ride the router's shared
/// socket.
pub(crate) fn build_source_set(
    socket_path: PathBuf,
    presence_tx: Option<daemon::PresenceSender>,
    connected: ConnectedSources,
) -> Vec<Box<dyn DynSource>> {
    let hook_router = HookRouter::new(socket_path)
        .with_presence_tx(presence_tx)
        .with_connected(connected);

    fn boxed(src: impl DynSource) -> Box<dyn DynSource> {
        Box::new(src)
    }
    [
        Some(boxed(hook_router)),
        ClaudeCodeSource::default_paths().map(boxed),
        AntigravitySource::default_paths().map(boxed),
        CodexSource::default_paths().map(boxed),
        CopilotSource::default_paths().map(boxed),
        OmpSource::default_paths().map(boxed),
        Some(boxed(GrokSource::default_paths())),
    ]
    .into_iter()
    .flatten()
    .collect()
}

#[cfg(test)]
thread_local! {
    /// The closed capacity channel's arm runs on this thread, counted like
    /// `SEATINGS`: guarded, it runs at most once instead of on every pass.
    static CAPS_CLOSED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The reducer event loop: gate + apply incoming `AgentEvent`s, merge daemon
/// presence, and run the reconcile sweep — an async shell over
/// [`super::gate`], which owns every decision.
pub(crate) async fn reducer_task(
    mut rx: TaggedReceiver,
    mut sink: SceneSink,
    mut floor_caps: tokio::sync::watch::Receiver<[usize; MAX_FLOORS]>,
    connected: ConnectedSources,
    mut presence_rx: tokio::sync::mpsc::UnboundedReceiver<PresenceMsg>,
    presence_exit_watch: Option<daemon::PresenceExitWatch>,
    today: DayCount,
) {
    let DayCount { day_of, file } = today;
    let mut reducer = Reducer::new().counting(day_of);
    // Disabled once the presence channel closes (all senders dropped) so its
    // `recv() -> None` branch can't busy-loop the select.
    let mut presence_open = true;
    // `&'static str`, NOT the raw wire name: `_pixtuoid_source` arrives verbatim
    // from socket JSON with no registry check and no length cap, so keying on it
    // lets a long-lived `run` accumulate an entry per distinct name seen.
    let mut gate_logged: std::collections::HashSet<&'static str> = std::collections::HashSet::new();
    let mut scene = SceneState::new(*floor_caps.borrow_and_update());
    // Disabled once its painter is gone, or never had one (`serve`), so the
    // closed channel can't busy-loop the select.
    let mut caps_open = true;
    let mut today_saver =
        file.map(|file| TodaySaver::boot(file, &mut scene, day_of(SystemTime::now())));
    if !sink.publish(&scene) {
        return;
    }
    // Ticks so exit-grace sweeps run even when no new events arrive.
    const SWEEP_TICK_INTERVAL_SECS: u64 = 1;
    let mut sweep_interval = tokio::time::interval(Duration::from_secs(SWEEP_TICK_INTERVAL_SECS));
    sweep_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        if let Some(saver) = &mut today_saver {
            saver.note(scene.today);
        }
        tokio::select! {
            event = rx.recv() => {
                let Some((transport, ev)) = event else { break };
                // A gated event mutates nothing, so publish only when it applied.
                if gate::apply_gated_event(
                    &mut reducer,
                    &mut scene,
                    ev,
                    transport,
                    &connected,
                    SystemTime::now(),
                    &mut gate_logged,
                ) && !sink.publish(&scene)
                {
                    tracing::warn!("scene reader gone or stalled — reducer stopping");
                    break;
                }
            }
            // Merged into SceneState::daemons, NEVER through the AgentId-pure
            // `Reducer::apply`. Routed by `DaemonInstanceKey`, so N instances of one
            // daemon need no per-source special-casing.
            update = presence_rx.recv(), if presence_open => {
                match update {
                    Some(PresenceMsg { key, delta }) => {
                        if let gate::PresenceGate::Applied { arm_pid } = gate::apply_gated_presence(
                            &mut scene,
                            &key,
                            delta,
                            &connected,
                            SystemTime::now(),
                        ) {
                            // Arming AFTER apply_presence is safe: the two touch
                            // DISJOINT state (the exit-watch pid map vs
                            // scene.daemons), and a dead pid's synthesized PidExited
                            // re-enters only on a LATER select iteration.
                            if let (Some(ew), Some(pid)) = (presence_exit_watch.as_ref(), arm_pid) {
                                ew.watch(&key, pid);
                            }
                            if !sink.publish(&scene) {
                                tracing::warn!("scene reader gone or stalled — reducer stopping");
                                break;
                            }
                        }
                    }
                    None => presence_open = false,
                }
            }
            // Re-seated the moment a painter publishes, so whoever a shrink
            // displaces takes a free desk, or is unseated, on that publish.
            changed = floor_caps.changed(), if caps_open => match changed {
                Ok(()) => {
                    scene.set_capacities(*floor_caps.borrow_and_update(), SystemTime::now());
                    if !sink.publish(&scene) {
                        tracing::warn!("scene reader gone or stalled — reducer stopping");
                        break;
                    }
                }
                Err(_) => {
                    #[cfg(test)]
                    CAPS_CLOSED.with(|n| n.set(n.get() + 1));
                    caps_open = false;
                }
            },
            _ = sweep_interval.tick() => {
                gate::reconcile_sweep_tick(
                    &mut reducer,
                    &mut scene,
                    &connected,
                    daemon::pid_alive,
                    SystemTime::now(),
                );
                if let Some(saver) = &mut today_saver {
                    saver.tick(scene.today, Instant::now());
                }
                if !sink.publish(&scene) {
                    tracing::warn!("scene reader gone or stalled — reducer stopping");
                    break;
                }
            }
        }
    }
    // A break above leaves the event it applied unseen.
    if let Some(saver) = &mut today_saver {
        saver.note(scene.today);
    }
}

async fn headless_loop(
    log: HeadlessLog,
    deaths_rx: tokio::sync::watch::Receiver<Vec<pixtuoid_core::source::manager::SourceDeath>>,
) -> Result<Option<QuitSignal>> {
    headless_loop_with_signal(
        log,
        deaths_rx,
        Box::pin(QuitArms::arm().signalled()),
        std::io::stdout(),
    )
    .await
}

/// `Ok(None)` when the reader left (`| head`) rather than a quit signal; an
/// error when it stopped reading.
async fn headless_loop_with_signal(
    log: HeadlessLog,
    mut deaths_rx: tokio::sync::watch::Receiver<Vec<pixtuoid_core::source::manager::SourceDeath>>,
    mut quit: std::pin::Pin<Box<dyn std::future::Future<Output = QuitSignal> + Send>>,
    out: impl std::io::Write + Send + 'static,
) -> Result<Option<QuitSignal>> {
    tracing::info!("pixtuoid headless mode — Ctrl-C to quit");
    let HeadlessLog { mut lines, queue } = log;
    // Stdout gets its own thread: a write into a pipe nobody drains parks that
    // thread, never this loop, which must still end the run.
    let (written_tx, mut written) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("headless-stdout".into())
        .spawn(move || {
            let _ = written_tx.send(write_log(&mut lines, out));
        })?;
    // Headless has no TUI footer and no stderr subscriber guarantee, so source
    // deaths must surface in the summary stream or a dead transport reads as a
    // silently empty office. Tracked by count: the watch Vec only grows.
    let mut deaths_seen = 0usize;
    loop {
        tokio::select! {
            () = queue.stalled() => anyhow::bail!(
                "the headless reader stopped reading; {} transitions unwritten",
                queue.unwritten()
            ),
            written = &mut written => {
                written.map_err(|_| anyhow::anyhow!("the headless stdout writer panicked"))??;
                tracing::info!("stdout closed — shutting down");
                return Ok(None);
            }
            Ok(()) = deaths_rx.changed() => {
                let deaths = deaths_rx.borrow_and_update().clone();
                for d in super::unseen_deaths(&deaths, &mut deaths_seen) {
                    queue.push(super::format_source_death(d));
                }
            }
            signal = &mut quit => {
                tracing::info!("shutting down");
                return Ok(Some(signal));
            }
        }
    }
}

/// Write `lines` to `out` until its reader leaves, since headless mode exists
/// to feed this stream (`| head` ends the run).
fn write_log(lines: &mut mpsc::Receiver<String>, out: impl std::io::Write) -> std::io::Result<()> {
    use std::io::Write;
    let mut out = crate::CliOut::new(out);
    while let Some(line) = lines.blocking_recv() {
        writeln!(out, "{line}")?;
        if out.closed() {
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::today::TodayFile;
    use crate::runtime::{FALLBACK_DESKS, TRANSITION_LOG_CAPACITY};
    use tokio::sync::watch;

    /// A reader that never drains: every write parks forever.
    struct Stalled;

    impl std::io::Write for Stalled {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            loop {
                std::thread::park();
            }
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// A session start, then `calls` calls that each start and end: a scene
    /// change per event, queued as one batch.
    async fn batch(calls: usize) -> pixtuoid_core::TaggedReceiver {
        use pixtuoid_core::AgentId;
        use pixtuoid_core::source::{AgentEvent, Transport};
        let id = AgentId::from_parts("claude-code", "s");
        let mut events = vec![AgentEvent::SessionStart {
            agent_id: id,
            source: "claude-code".into(),
            session_id: "s".into(),
            cwd: PathBuf::from("/proj"),
            parent_id: None,
        }];
        for n in 0..calls {
            events.push(AgentEvent::tool_use_start(
                id,
                Some(format!("t{n}")),
                Some("Bash".into()),
            ));
            events.push(AgentEvent::ToolUseEnd {
                agent_id: id,
                tool_use_id: Some(format!("t{n}")),
            });
        }
        let (tx, rx) = tokio::sync::mpsc::channel(events.len());
        for ev in events {
            tx.send((Transport::Jsonl, ev))
                .await
                .expect("the batch queues");
        }
        rx
    }

    /// Folds `events` to its end, publishing to `sink`.
    async fn reduce(events: pixtuoid_core::TaggedReceiver, sink: SceneSink) {
        reduce_saving(events, sink, None).await;
    }

    fn the_day(_: SystemTime) -> jiff::civil::Date {
        jiff::civil::date(2026, 6, 1)
    }

    /// [`reduce`], with the day's count in `file`.
    async fn reduce_saving(
        events: pixtuoid_core::TaggedReceiver,
        sink: SceneSink,
        file: Option<TodayFile>,
    ) {
        let (_presence_tx, presence_rx) = tokio::sync::mpsc::unbounded_channel();
        reducer_task(
            events,
            sink,
            tokio::sync::watch::channel([FALLBACK_DESKS; MAX_FLOORS]).1,
            ConnectedSources::new(["claude-code".to_string()].into()),
            presence_rx,
            None,
            DayCount {
                day_of: the_day,
                file,
            },
        )
        .await;
    }

    /// The one reducer every front end runs keeps the count, on from what an
    /// earlier run saved, and a replay stays out of it.
    #[tokio::test]
    async fn every_front_end_counts_on_from_the_saved_day() {
        use pixtuoid_core::state::Today;

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("today.json");
        let saved = Today::new(the_day(SystemTime::UNIX_EPOCH), 0, 5);
        let json = serde_json::to_string(&saved).expect("it encodes");
        std::fs::write(&path, json).expect("it writes");

        let mut events = batch(1).await;
        let (tx, rx) = tokio::sync::mpsc::channel(8);
        while let Ok(queued) = events.try_recv() {
            tx.send(queued).await.expect("it queues");
        }
        tx.send(hook_call("live")).await.expect("it queues");
        drop(tx);

        let (sink, scene) = SceneSink::latest([FALLBACK_DESKS; MAX_FLOORS]);
        reduce_saving(rx, sink, Some(TodayFile::at(path.clone()))).await;
        let today = scene.borrow().today.expect("a count");
        assert_eq!(
            (today.tokens, today.tool_calls),
            (0, 6),
            "the hook's call on the saved five, the unbracketed transcript's none"
        );
        assert_eq!(
            saved_at(&path),
            Some(today),
            "the loop's end saves what no tick reached"
        );
    }

    /// `serve` has no painter, so its capacity channel is closed from the start:
    /// the guarded arm runs at most once, not on every pass of the loop.
    #[tokio::test]
    async fn a_closed_capacity_channel_is_polled_at_most_once() {
        super::CAPS_CLOSED.with(|n| n.set(0));
        let (sink, _scene) = SceneSink::latest([FALLBACK_DESKS; MAX_FLOORS]);
        let (_presence_tx, presence_rx) = tokio::sync::mpsc::unbounded_channel();
        let (caps_tx, caps_rx) = watch::channel([FALLBACK_DESKS; MAX_FLOORS]);
        drop(caps_tx);
        reducer_task(
            batch(16).await,
            sink,
            caps_rx,
            ConnectedSources::new(["claude-code".to_string()].into()),
            presence_rx,
            None,
            DayCount {
                day_of: the_day,
                file: None,
            },
        )
        .await;
        assert!(super::CAPS_CLOSED.with(std::cell::Cell::get) <= 1);
    }

    /// The capacities a painter publishes re-seat the scene it reads,
    /// a smaller set keeping whoever it can't seat.
    #[tokio::test]
    async fn a_published_layout_reseats_the_scene() {
        use pixtuoid_core::source::{AgentEvent, Transport};
        let (tx, rx) = tokio::sync::mpsc::channel(8);
        let (caps_tx, caps_rx) = watch::channel([FALLBACK_DESKS; MAX_FLOORS]);
        let (sink, mut scene) = SceneSink::latest([FALLBACK_DESKS; MAX_FLOORS]);
        let (_presence_tx, presence_rx) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(reducer_task(
            rx,
            sink,
            caps_rx,
            ConnectedSources::new(["claude-code".to_string()].into()),
            presence_rx,
            None,
            DayCount {
                day_of: the_day,
                file: None,
            },
        ));
        for key in ["a", "b"] {
            let start = AgentEvent::SessionStart {
                agent_id: pixtuoid_core::AgentId::from_parts("claude-code", key),
                source: "claude-code".into(),
                session_id: key.into(),
                cwd: PathBuf::from("/proj"),
                parent_id: None,
            };
            tx.send((Transport::Hook, start)).await.expect("it queues");
        }
        let seated = |want: usize| {
            move |scene: &Arc<SceneState>| {
                scene.agents.len() == 2
                    && scene.agents.values().filter(|a| a.desk.is_some()).count() == want
            }
        };
        let within = Duration::from_secs(5);
        tokio::time::timeout(within, scene.wait_for(seated(2)))
            .await
            .expect("both seated")
            .expect("the reducer runs");
        let mut one_desk = [0; MAX_FLOORS];
        one_desk[0] = 1;
        crate::runtime::pipeline::publish_floor_caps(&caps_tx, one_desk);
        tokio::time::timeout(within, scene.wait_for(seated(1)))
            .await
            .expect("one is unseated")
            .expect("the reducer runs");
    }

    fn saved_at(path: &std::path::Path) -> Option<pixtuoid_core::state::Today> {
        serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
    }

    fn hook_call(tool_use_id: &str) -> (pixtuoid_core::Transport, pixtuoid_core::AgentEvent) {
        (
            pixtuoid_core::Transport::Hook,
            pixtuoid_core::AgentEvent::tool_use_start(
                pixtuoid_core::AgentId::from_parts("claude-code", "s"),
                Some(tool_use_id.into()),
                Some("Bash".into()),
            ),
        )
    }

    /// The session's start: a call registers nothing without it.
    fn session_start() -> (pixtuoid_core::Transport, pixtuoid_core::AgentEvent) {
        (
            pixtuoid_core::Transport::Hook,
            pixtuoid_core::AgentEvent::SessionStart {
                agent_id: pixtuoid_core::AgentId::from_parts("claude-code", "s"),
                source: "claude-code".into(),
                session_id: "s".into(),
                cwd: PathBuf::from("/proj"),
                parent_id: None,
            },
        )
    }

    /// Until a tick has saved `calls`, so the next tick is a second off.
    async fn saved_by_a_tick(path: &std::path::Path, calls: u64) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while saved_at(path).map(|today| today.tool_calls) != Some(calls) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("a tick writes the count while the run goes on");
    }

    /// The reader gone, the event that finds it so ends the loop before its top
    /// notes the count.
    #[tokio::test]
    async fn the_event_that_ends_the_run_is_saved() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("today.json");
        let (tx, rx) = tokio::sync::mpsc::channel(8);
        let (sink, scene) = SceneSink::latest([FALLBACK_DESKS; MAX_FLOORS]);
        let run = tokio::spawn(reduce_saving(rx, sink, Some(TodayFile::at(path.clone()))));
        tx.send(session_start()).await.expect("it queues");
        tx.send(hook_call("first")).await.expect("it queues");
        saved_by_a_tick(&path, 1).await;
        drop(scene);
        tx.send(hook_call("last")).await.expect("it queues");
        run.await.expect("the reducer stops on its reader");
        assert_eq!(saved_at(&path).map(|today| today.tool_calls), Some(2));
    }

    /// `run` ends its runtime as `run_async` returns, cancelling the reducer's
    /// task where it parks, with no line after its loop to reach. A tick's write
    /// comes first, so the throttle leaves the last count to that end, which
    /// its bound still waits for.
    #[test]
    fn a_runtime_ended_at_quit_still_saves_the_count() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("today.json");
        let (tx, ending) = super::super::on_runtime(|rt| {
            let tx = rt.block_on(async {
                let (tx, rx) = tokio::sync::mpsc::channel(8);
                let (sink, mut scene) = SceneSink::latest([FALLBACK_DESKS; MAX_FLOORS]);
                tokio::spawn(reduce_saving(rx, sink, Some(TodayFile::at(path.clone()))));
                tx.send(session_start()).await.expect("it queues");
                tx.send(hook_call("first")).await.expect("it queues");
                saved_by_a_tick(&path, 1).await;
                tx.send(hook_call("last")).await.expect("it queues");
                scene
                    .wait_for(|scene| scene.today.is_some_and(|today| today.tool_calls == 2))
                    .await
                    .expect("the reducer publishes");
                assert_eq!(saved_at(&path).map(|today| today.tool_calls), Some(1));
                tx
            });
            (tx, Instant::now())
        })
        .expect("a runtime");
        let waited = ending.elapsed();
        drop(tx);
        let last = || saved_at(&path).map(|today| today.tool_calls);
        if waited < crate::EXIT_WAIT {
            assert_eq!(last(), Some(2), "the end returned with the count unsaved");
        } else {
            // The disk outlasted the bound, which let the quit go on, as it
            // must for a stalled one: the write it left behind still lands.
            pixtuoid_core::harness::wait_until(
                "the last count",
                crate::panels::noted::SETTLES_WITHIN,
                || Ok(last() == Some(2)),
            )
            .expect("the end's write lands");
        }
    }

    #[test]
    fn build_source_set_wires_every_transcript_bearing_source_plus_the_hook_router() {
        use pixtuoid_core::source::registry::{self, descriptor_for};
        use std::collections::BTreeSet;

        // Pinned so every source's root resolves.
        let home = tempfile::tempdir().unwrap();
        let vars = [
            ("CODEX_HOME", None),
            ("HOME", Some(home.path().as_os_str())),
            ("USERPROFILE", Some(home.path().as_os_str())),
        ];
        let sources = temp_env::with_vars(vars, || {
            build_source_set(
                PathBuf::from("/tmp/pixtuoid-test.sock"),
                None,
                ConnectedSources::default(),
            )
        });
        let built: BTreeSet<&str> = sources.iter().map(|s| s.name()).collect();

        // The HookRouter is infrastructure, not a registered CLI: it has no
        // descriptor, so it is excluded from the transcript check below.
        assert!(
            built.contains("hook-router"),
            "the shared-socket HookRouter must be spawned (else hook signals never decode)"
        );

        let transcript_built: BTreeSet<&str> = built
            .iter()
            .copied()
            .filter(|&n| n != "hook-router")
            .collect();
        let expected: BTreeSet<&str> = registry::registered_source_names()
            .filter(|&name| descriptor_for(name).is_some_and(|d| d.line_decoder().is_some()))
            .collect();
        assert_eq!(
            transcript_built, expected,
            "build_source_set's transcript sources diverged from the registry: a \
             transcript-bearing source is registered but not built (it would never \
             spawn), or a built source isn't registered"
        );
    }

    #[test]
    fn a_codex_home_that_is_no_directory_builds_no_codex_watcher() {
        let home = tempfile::tempdir().unwrap();
        let missing = home.path().join("codx");
        let vars = [
            ("CODEX_HOME", Some(missing.as_os_str())),
            ("HOME", Some(home.path().as_os_str())),
            ("USERPROFILE", Some(home.path().as_os_str())),
        ];
        let built: Vec<String> = temp_env::with_vars(vars, || {
            build_source_set(
                PathBuf::from("/tmp/pixtuoid-test.sock"),
                None,
                ConnectedSources::default(),
            )
            .iter()
            .map(|s| s.name().to_owned())
            .collect()
        });
        assert!(!built.iter().any(|n| n == "codex"), "{built:?}");
        assert!(built.iter().any(|n| n == "claude-code"), "{built:?}");
    }

    /// A transcript read hands over a call's start and end together: both
    /// states reach the log, though no scene shows the first.
    #[tokio::test]
    async fn a_call_that_starts_and_ends_in_one_batch_logs_both_states() {
        let (sink, mut log) = SceneSink::transitions(TRANSITION_LOG_CAPACITY);
        reduce(batch(1).await, sink).await;
        let mut lines = Vec::new();
        while let Ok(line) = log.lines.try_recv() {
            lines.push(line);
        }
        assert_eq!(
            lines,
            [
                "agents=[] daemons=[]",
                "agents=[cc\u{b7}proj@0:idle] daemons=[]",
                "agents=[cc\u{b7}proj@0:running(Bash)] daemons=[]",
                "agents=[cc\u{b7}proj@0:idle] daemons=[]",
            ]
        );
    }

    /// The reducer outruns a reader that stopped reading: it never waits on
    /// the reader, and the run ends with an error, the log still complete up to
    /// where it stopped.
    #[tokio::test]
    async fn a_stalled_reader_ends_the_run_and_never_blocks_the_reducer() {
        const CAPACITY: usize = 2;
        let (sink, log) = SceneSink::transitions(CAPACITY);
        tokio::time::timeout(Duration::from_secs(5), reduce(batch(CAPACITY).await, sink))
            .await
            .expect("the reducer never blocks on its reader");
        let (_deaths_tx, deaths_rx) = watch::channel(Vec::new());
        let err =
            headless_loop_with_signal(log, deaths_rx, Box::pin(std::future::pending()), Stalled)
                .await
                .expect_err("a stalled reader ends the run");
        let msg = err.to_string();
        assert!(
            msg.starts_with("the headless reader stopped reading; ")
                && msg.ends_with(" transitions unwritten"),
            "{msg}"
        );
    }

    /// No line is merged or dropped for a reader that drains as it goes.
    #[tokio::test]
    async fn a_reader_that_keeps_up_gets_every_line() {
        const LINES: usize = 10_000;
        let (_sink, log) = SceneSink::transitions(TRANSITION_LOG_CAPACITY);
        let sent: Vec<String> = (0..LINES).map(|n| format!("line {n}")).collect();
        for line in &sent {
            assert!(log.queue.push(line.clone()));
        }
        let out = crate::test_capture::Buf::default();
        let (quit_tx, quit_rx) = tokio::sync::oneshot::channel::<()>();
        let (_deaths_tx, deaths_rx) = watch::channel(Vec::new());
        let run = tokio::spawn(headless_loop_with_signal(
            log,
            deaths_rx,
            Box::pin(async move {
                let _ = quit_rx.await;
                QuitSignal::test()
            }),
            out.clone(),
        ));
        tokio::time::timeout(Duration::from_secs(5), async {
            while out.text().lines().count() < LINES {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("the writer drains the queue");
        let _ = quit_tx.send(());
        assert!(matches!(run.await, Ok(Ok(Some(_)))));
        assert_eq!(out.text().lines().collect::<Vec<_>>(), sent);
    }

    #[tokio::test]
    async fn headless_loop_shuts_down_on_a_delivered_signal() {
        let (_sink, log) = SceneSink::transitions(TRANSITION_LOG_CAPACITY);
        let (_deaths_tx, deaths_rx) = watch::channel(Vec::new());
        let fired = headless_loop_with_signal(
            log,
            deaths_rx,
            Box::pin(async { QuitSignal::test() }),
            std::io::sink(),
        )
        .await
        .expect("a delivered quit signal is a clean shutdown");
        assert_eq!(fired, Some(QuitSignal::test()));
    }

    #[tokio::test]
    async fn a_source_death_reaches_the_headless_reader_once() {
        let (_sink, log) = SceneSink::transitions(TRANSITION_LOG_CAPACITY);
        let deaths = ["codex", "grok"]
            .map(|source| pixtuoid_core::source::manager::SourceDeath::new(source, "gone"));
        let (deaths_tx, deaths_rx) = watch::channel(Vec::new());
        let out = crate::test_capture::Buf::default();
        let (quit_tx, quit_rx) = tokio::sync::oneshot::channel::<()>();
        let run = tokio::spawn(headless_loop_with_signal(
            log,
            deaths_rx,
            Box::pin(async move {
                let _ = quit_rx.await;
                QuitSignal::test()
            }),
            out.clone(),
        ));
        let lines = |n: usize| {
            let out = out.clone();
            tokio::time::timeout(Duration::from_secs(5), async move {
                // A line is out once its newline is, a write of its own.
                while out.text().matches('\n').count() < n {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            })
        };
        deaths_tx.send(deaths[..1].to_vec()).unwrap();
        lines(1).await.expect("the first death's line");
        deaths_tx.send(deaths.to_vec()).unwrap();
        lines(2).await.expect("the second death's line");
        let _ = quit_tx.send(());
        assert!(matches!(run.await, Ok(Ok(Some(_)))));
        let each = deaths.map(|death| crate::runtime::format_source_death(&death) + "\n");
        assert_eq!(out.text(), each.concat());
    }

    #[tokio::test]
    async fn headless_loop_ends_when_the_reader_leaves() {
        let (_sink, log) = SceneSink::transitions(TRANSITION_LOG_CAPACITY);
        assert!(log.queue.push("agents=[] daemons=[]".into()));
        let (_deaths_tx, deaths_rx) = watch::channel(Vec::new());
        let res = tokio::time::timeout(
            Duration::from_secs(5),
            headless_loop_with_signal(
                log,
                deaths_rx,
                Box::pin(std::future::pending()),
                crate::test_io::FailOnce::new(0, std::io::ErrorKind::BrokenPipe),
            ),
        )
        .await;
        assert!(
            matches!(res, Ok(Ok(None))),
            "a closed stdout is a clean end of the run, got {res:?}"
        );
    }
}
