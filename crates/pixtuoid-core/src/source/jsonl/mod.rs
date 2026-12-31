use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use anyhow::Result;
use notify::RecursiveMode;
use tokio::sync::Mutex;
use tracing::{debug, warn};

use crate::source::exit_watch::ExitWatch;
use crate::source::{DEFAULT_POLL_INTERVAL, TaggedSender};

mod follow;
mod health;
mod liveness;
mod root_watch;
#[cfg(test)]
mod tests;
mod walk;

pub use liveness::LivenessProbe;
pub use liveness::ProbeSnapshot;

use follow::Follower;
pub(crate) use health::FailureLatch;
use liveness::{
    NEGATIVE_VOUCH_MIN_SPAN, ProbeLadder, emit_proof_of_life, emit_session_exit,
    refresh_probe_snapshot,
};
pub(crate) use root_watch::{Nudge, Reconciled, RootWatch, Wake, absolute_root};
use walk::{RootRead, scan_root, walk_jsonl};

use crate::source::decoder::LineDecoder;
use crate::source::first_sight::{HeadLabel, Sight};

use crate::source::decoder::PathClassifier;
use crate::source::decoder::{HeadFilter, MetaFile};
pub use crate::source::decoder::{IdDeriver, TailActivity};

/// The name a transcript's path gives its agent: a subagent's, whose folder is
/// its parent's (`claude_code/fixtures/subagent-hermetic`,
/// `omp/fixtures/subagent-hermetic`).
pub(crate) type PathLabel = fn(&Path) -> Option<String>;

/// Reads a transcript tail into a [`TailActivity`] verdict. A source supplies one
/// once a write that is not its session's is OBSERVED on its wire
/// (`claude_code::cc_activity_recency`, `omp::omp_activity_recency`): a per-source
/// wire fact, not a policy. Every other source keeps the mtime proxy.
pub(crate) type ActivityRecency = fn(&[u8]) -> TailActivity;

fn no_activity_recency(_tail: &[u8]) -> TailActivity {
    TailActivity::Unknown
}

/// Derives a first-sight cwd from the transcript PATH when the content
/// head-scan yields none (default: never). **grok** overrides it: its
/// transcript lines carry NO cwd anywhere — the cwd lives in a record its
/// session id names — so without this every grok registration would start
/// empty-cwd and ride the reducer's unknown-cwd reap.
pub(crate) type CwdDeriver = fn(&Path) -> Option<PathBuf>;

fn no_cwd_from_path(_p: &Path) -> Option<PathBuf> {
    None
}

#[derive(Clone, Copy)]
struct SourceDecoders {
    decode_line: LineDecoder,
    path_label: Option<PathLabel>,
    activity_recency: ActivityRecency,
    id_derive: folded::FoldedDeriver,
    classifier: PathClassifier,
    head_filter: Option<HeadFilter>,
    meta_file: Option<MetaFile>,
    cwd_derive: CwdDeriver,
    head_label: Option<HeadLabel>,
}

impl SourceDecoders {
    /// The [`ActivityRecency`] verdict on `tail`, or none while its last line is
    /// still being written: a verdict that gates the file parks past that line.
    fn tail_activity(&self, tail: &[u8]) -> TailActivity {
        if tail.ends_with(b"\n") {
            (self.activity_recency)(tail)
        } else {
            TailActivity::Unknown
        }
    }
}

/// The `IdDeriver` behind its only legal caller.
///
/// Every id in the watcher must be derived from a path folded through
/// [`walk::id_path`], or the consumer computes it in a different id-space than
/// the producer. The fn pointer lives in a module the sibling
/// `walk`/`liveness` modules are not inside, so an un-folded
/// derivation is a compile error rather than a review catch.
mod folded {
    use std::path::Path;

    #[derive(Debug, Clone, Copy)]
    pub(super) struct FoldedDeriver(super::IdDeriver);

    impl FoldedDeriver {
        pub(super) fn new(f: super::IdDeriver) -> Self {
            Self(f)
        }

        /// The id for `path`, folded. THE only way to reach the deriver.
        pub(super) fn id_for(&self, path: &Path) -> String {
            (self.0)(&super::walk::id_path(path))
        }
    }
}

#[derive(Clone, Copy)]
struct WatchCtx<'a> {
    source: &'a Arc<str>,
    cursors: &'a Arc<Mutex<HashMap<PathBuf, u64>>>,
    /// First-sight state, by path: a claim, an end, or a head refusal.
    seen: &'a Arc<Mutex<HashMap<PathBuf, Sight>>>,
    tx: &'a TaggedSender,
    /// Recency window for the first-sight gate (an older file is seeded at EOF
    /// without a SessionStart). One window for the whole watch, so every path
    /// that can first-see a file gates identically (#85).
    window: Duration,
    /// Most recent liveness-probe snapshot (session ids in `IdDeriver` space),
    /// refreshed once per scan pass; notify-driven single-file walks reuse it —
    /// staleness is fine because the probe is ADDITIVE-ONLY (it can only admit,
    /// never gate). `emit_session_exit` is a second writer: it purges a
    /// confirmed-dead id so a probe-failure pass can't re-admit it.
    live: &'a Arc<Mutex<HashSet<String>>>,
    /// What an event-driven walk follows a first sight with; `scan_root`
    /// drops it.
    follower: Option<&'a Follower>,
}

struct ScanState {
    /// The probe ladder: the negative-vouch hysteresis (a probe-missing id must
    /// stay missing for `NEGATIVE_VOUCH_MIN_SPAN` before its exit fires, so a
    /// probe blip can't end a live session) plus the `pid → ids` bindings the
    /// instant-exit arm joins on.
    ladder: ProbeLadder,
    root_read: RootRead,
}

impl ScanState {
    fn new(negative_vouch_min_span: Duration) -> Self {
        Self {
            ladder: ProbeLadder::new(negative_vouch_min_span),
            root_read: RootRead::default(),
        }
    }
}

/// Tails a source's transcript directory, decoding each `.jsonl` append into
/// `AgentEvent`s. Built with [`JsonlWatcher::new`] plus the `with_*` builders;
/// [`JsonlWatcher::run`] drives the watch loop.
pub struct JsonlWatcher {
    root: PathBuf,
    initial_window: Duration,
    source_name: String,
    decoders: SourceDecoders,
    liveness_probe: Option<LivenessProbe>,
    poll_interval: Duration,
    negative_vouch_min_span: Duration,
    writer_holds_open: bool,
}

impl std::fmt::Debug for JsonlWatcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JsonlWatcher")
            .field("root", &self.root)
            .field("source_name", &self.source_name)
            .field("initial_window", &self.initial_window)
            .field("poll_interval", &self.poll_interval)
            .field("liveness_probe", &self.liveness_probe.is_some())
            .finish_non_exhaustive()
    }
}

const DEFAULT_INITIAL_WINDOW: Duration = Duration::from_secs(3600);

/// How far a sprite may lag a transcript that only a look at the file itself shows
/// has grown. A quiet one costs an open and a close each time.
const HELD_OPEN_INTERVAL: Duration = Duration::from_secs(1);

/// Test-only seam: forces every recursive root watch in this process onto a
/// polling backend (`notify::PollWatcher`) at `interval`, instead of the native
/// FSEvents/inotify watcher. Set once — later calls are ignored. Integration
/// tests use it because a real FSEvents stream costs tens of seconds of
/// setup/teardown per `TempDir` on macOS.
#[doc(hidden)]
pub fn force_polling_backend_for_tests(interval: Duration) {
    let _ = TEST_POLL_OVERRIDE.set(interval);
}

static TEST_POLL_OVERRIDE: OnceLock<Duration> = OnceLock::new();

/// The root watch's events as the watch loop takes them: each `.jsonl` path
/// to walk, and a rescan wherever events may have been lost.
#[derive(Clone)]
struct RootEvents {
    paths: tokio::sync::mpsc::Sender<PathBuf>,
    rescan: Nudge,
    health: FailureLatch,
    backpressure: FailureLatch,
}

impl notify::EventHandler for RootEvents {
    fn handle_event(&mut self, res: notify::Result<notify::Event>) {
        let event = match res {
            Ok(event) => event,
            Err(e) => {
                if self.health.on_failure() {
                    warn!(
                        error = ?e,
                        "file-watch backend error; events may have been lost — the poll \
                         backstop covers until it recovers"
                    );
                }
                // Also how a recursive watch reports a subtree it failed to
                // cover (notify's `docs/UPGRADING_V8_TO_V9.md:306-309` at
                // `notify-9.0.0`).
                self.rescan.send();
                return;
            }
        };
        if self.health.on_success() {
            tracing::info!("file-watch backend is delivering events again");
        }
        // Before the paths, which a rescan may lack (notify's
        // `docs/UPGRADING_V8_TO_V9.md:358-360` at `notify-9.0.0`).
        if event.need_rescan() {
            self.rescan.send();
            return;
        }
        for path in event.paths {
            if path.extension().and_then(|s| s.to_str()) != Some("jsonl") {
                continue;
            }
            match self.paths.try_send(path) {
                Ok(()) => {
                    if self.backpressure.on_success() {
                        tracing::info!("notify path channel draining again");
                    }
                }
                Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
                    if self.backpressure.on_failure() {
                        tracing::warn!(
                            "notify path channel saturated under load — dropping paths; a rescan re-walks them"
                        );
                    }
                    self.rescan.send();
                }
                Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {}
            }
        }
    }
}

impl JsonlWatcher {
    /// A watcher over `root` reading `source`'s transcripts as its registry row
    /// says, so there is no per-source `run()` wiring to forget and the offline
    /// `harness::Drive` reads the same row. `None` when `source` has no
    /// transcripts: a watcher that fell back to some other decoder would decode
    /// nothing and say nothing.
    pub fn new(root: PathBuf, source: String) -> Option<Self> {
        let row = crate::source::registry::transcript_for(&source)?;
        let native = row.native;
        Some(Self {
            decoders: SourceDecoders {
                decode_line: row.line_decoder,
                path_label: native.path_label,
                activity_recency: native.activity_recency.unwrap_or(no_activity_recency),
                id_derive: folded::FoldedDeriver::new(row.id_from_path),
                classifier: row.classifier,
                head_filter: row.head_filter,
                meta_file: row.meta_file,
                cwd_derive: native.cwd_derive.unwrap_or(no_cwd_from_path),
                head_label: native.head_label,
            },
            root: absolute_root(root),
            initial_window: DEFAULT_INITIAL_WINDOW,
            source_name: source,
            liveness_probe: None,
            poll_interval: DEFAULT_POLL_INTERVAL,
            negative_vouch_min_span: NEGATIVE_VOUCH_MIN_SPAN,
            writer_holds_open: false,
        })
    }

    /// Override the recency window a first-sight transcript must fall within to
    /// seed at EOF (default `DEFAULT_INITIAL_WINDOW`).
    #[must_use]
    pub fn with_initial_window(mut self, window: Duration) -> Self {
        self.initial_window = window;
        self
    }

    /// Test-only seam: shrinks the `scan_root` poll backstop so the poll arm is
    /// testable without waiting a [`DEFAULT_POLL_INTERVAL`] per tick.
    /// Production never calls this.
    #[doc(hidden)]
    #[must_use]
    pub fn with_poll_interval(mut self, interval: Duration) -> Self {
        self.poll_interval = interval;
        self
    }

    /// Test-only seam: shrinks the [`NEGATIVE_VOUCH_MIN_SPAN`] confirmation
    /// window so the negative-vouch exit path is testable. Production never
    /// calls this.
    #[doc(hidden)]
    #[must_use]
    pub fn with_negative_vouch_min_span(mut self, span: Duration) -> Self {
        self.negative_vouch_min_span = span;
        self
    }

    /// Attach a liveness probe (default: none) so the watcher gates first-sight
    /// seeding on a live-session check and drives ongoing liveness rather than
    /// transcript content.
    #[must_use]
    pub fn with_liveness_probe(mut self, probe: LivenessProbe) -> Self {
        self.liveness_probe = Some(probe);
        self
    }

    /// Attach a liveness probe over the watch root itself (an open-fd scan),
    /// handed the root as this watcher spells it. An open fd vouches only
    /// because the writer holds its transcript open, which is also what needs
    /// the [`Follower`].
    pub(crate) fn with_root_probe(mut self, probe: fn(&Path) -> Option<ProbeSnapshot>) -> Self {
        self.writer_holds_open = true;
        let root = self.root.clone();
        self.with_liveness_probe(Arc::new(move || probe(&root)))
    }

    /// The initial seed, the `DEFAULT_POLL_INTERVAL` poll, and the pass after a
    /// nudge re-attaches the watch root or the watch loses events all run this
    /// SAME sequence.
    async fn run_scan_pass(
        &self,
        ctx: &WatchCtx<'_>,
        scan_state: &mut ScanState,
        exit_watch: Option<&ExitWatch>,
        decoders: SourceDecoders,
    ) {
        let healthy = refresh_probe_snapshot(
            self.liveness_probe.as_ref(),
            &mut scan_state.ladder,
            exit_watch,
            decoders,
            ctx,
        )
        .await;
        scan_root(&self.root, decoders, ctx, &mut scan_state.root_read).await;
        if healthy {
            if let Some(follower) = ctx.follower {
                let started = follower.reconcile(
                    ctx.seen.lock().await.keys(),
                    &*ctx.live.lock().await,
                    |path| decoders.id_derive.id_for(path),
                );
                for path in started {
                    walk_jsonl(&path, decoders, ctx, false).await;
                }
            }
            emit_proof_of_life(ctx.live, ctx.source, ctx.tx).await;
        }
    }

    /// Consume the watcher: watch the root, read what it already holds, and feed
    /// each decoded event to `tx`.
    ///
    /// # Errors
    ///
    /// If the watch root cannot be read at boot, or exists but cannot be watched.
    pub async fn run(self, tx: TaggedSender) -> Result<()> {
        let cursors: Arc<Mutex<HashMap<PathBuf, u64>>> = Arc::new(Mutex::new(HashMap::new()));
        let seen_sessions: Arc<Mutex<HashMap<PathBuf, Sight>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let live: Arc<Mutex<HashSet<String>>> = Arc::new(Mutex::new(HashSet::new()));
        let mut scan_state = ScanState::new(self.negative_vouch_min_span);

        // Instant exit: a probed watcher spawns ONE detached ExitWatch thread so a
        // bound OS process dying becomes a SessionEnd in milliseconds, ahead of the
        // negative vouch and the TTL/stale sweeps. Purely additive — spawn() is None
        // on unsupported platforms, and a dead thread just stops sending.
        let (exit_tx, mut exit_rx) = tokio::sync::mpsc::unbounded_channel::<i32>();
        let exit_watch = if self.liveness_probe.is_some() {
            ExitWatch::spawn(exit_tx.clone())
        } else {
            None
        };
        // TRAP: the only long-lived sender is owned by the ExitWatch thread. With
        // no probe wired or a failed spawn, every sender would drop right here and
        // `exit_rx.recv()` would resolve `Ready(None)` on every select! pass — a
        // wasted poll on every loop iteration, forever. Park one clone so the arm
        // stays forever-pending in exactly those cases.
        let _exit_keepalive = exit_watch.is_none().then(|| exit_tx.clone());
        drop(exit_tx);

        // Bound on buffered notify PATHS (#585) so a reducer stall can't grow it
        // without limit; drop-on-Full is safe because a rescan re-walks.
        const NOTIFY_PATH_CHANNEL_CAP: usize = 1024;
        let (notify_tx, mut notify_rx) =
            tokio::sync::mpsc::channel::<PathBuf>(NOTIFY_PATH_CHANNEL_CAP);
        let (rescan, mut rescans) = Nudge::channel();
        let root_events = RootEvents {
            paths: notify_tx,
            rescan,
            health: FailureLatch::default(),
            backpressure: FailureLatch::default(),
        };
        let follower = self
            .writer_holds_open
            .then(|| Follower::spawn(root_events.clone()))
            .flatten();
        let (nudge, mut nudges) = Nudge::channel();
        let mut root_watch = RootWatch::new(
            self.root.clone(),
            RecursiveMode::Recursive,
            root_events,
            nudge,
        );
        // The root is another CLI's, and auto-detect keys on its presence, so it
        // is never created: the anchor reports its appearance. One that can't
        // be read, or exists and can't be watched, at boot is a watch failure (#157).
        root_watch.reconcile(Wake::Poll).await?;

        let source_arc: Arc<str> = Arc::from(self.source_name.as_str());
        let decoders = self.decoders;

        // The initial seed rides the same `scan_root` → `walk_jsonl` path every
        // later scan uses, so a file is gated identically (recency + its end)
        // no matter which pass first sees it (#85).
        {
            let ctx = WatchCtx {
                source: &source_arc,
                cursors: &cursors,
                seen: &seen_sessions,
                tx: &tx,
                window: self.initial_window,
                live: &live,
                follower: follower.as_ref(),
            };
            self.run_scan_pass(&ctx, &mut scan_state, exit_watch.as_ref(), decoders)
                .await;
        }

        // An INTERVAL hoisted outside the loop, not a per-iteration sleep: a sleep
        // re-created per iteration resets its deadline on every notify event, so
        // sustained notify traffic starves scan_root indefinitely. Delay (not the
        // Burst default) so a long stall doesn't fire catch-up scans back-to-back.
        let mut poll = tokio::time::interval(self.poll_interval);
        poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // An interval's first tick completes immediately; the seed already scanned.
        poll.tick().await;
        let mut held_open = tokio::time::interval(HELD_OPEN_INTERVAL);
        held_open.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        loop {
            let source_arc = source_arc.clone();
            let ctx = WatchCtx {
                source: &source_arc,
                cursors: &cursors,
                seen: &seen_sessions,
                tx: &tx,
                window: self.initial_window,
                live: &live,
                follower: follower.as_ref(),
            };
            tokio::select! {
                Some(()) = nudges.recv() => {
                    if root_watch.reconcile_logged(Wake::Nudge).await == Reconciled::Attached {
                        // What was written before the watch existed.
                        self.run_scan_pass(&ctx, &mut scan_state, exit_watch.as_ref(), decoders)
                            .await;
                    }
                }
                Some(path) = notify_rx.recv() => {
                    walk_jsonl(&path, decoders, &ctx, false).await;
                }
                Some(()) = rescans.recv() => {
                    // What the poll would find of the lost events, found now.
                    self.run_scan_pass(&ctx, &mut scan_state, exit_watch.as_ref(), decoders)
                        .await;
                }
                _ = poll.tick() => {
                    root_watch.reconcile_logged(Wake::Poll).await;
                    self.run_scan_pass(&ctx, &mut scan_state, exit_watch.as_ref(), decoders)
                        .await;
                }
                // NTFS reports a write to a file its writer holds open only once a handle
                // on it closes (https://devblogs.microsoft.com/oldnewthing/20111226-00/?p=8813).
                // No `Follower`: the open-fd probe its release rides is a no-op here, and a
                // look needs none.
                _ = held_open.tick(), if cfg!(windows) && self.writer_holds_open => {
                    let claimed: Vec<PathBuf> = seen_sessions
                        .lock()
                        .await
                        .iter()
                        .filter(|(_, sight)| matches!(sight, Sight::Claimed(_)))
                        .map(|(path, _)| path.clone())
                        .collect();
                    for path in claimed {
                        walk_jsonl(&path, decoders, &ctx, false).await;
                    }
                }
                Some(pid) = exit_rx.recv() => {
                    // `pid_died` translates through the pid→ids binding AND disarms
                    // the negative vouch for each id, so the slower rung can't
                    // re-confirm the exit we're about to emit.
                    for id in scan_state.ladder.pid_died(pid) {
                        debug!(pid, session_id = ?id, "instant exit: pid died; emitting SessionEnd");
                        emit_session_exit(&id, decoders, &ctx).await;
                    }
                }
            }
        }
    }
}
