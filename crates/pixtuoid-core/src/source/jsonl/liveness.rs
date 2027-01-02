use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Mutex;
use tracing::debug;

use crate::AgentId;
use crate::source::exit_watch::ExitWatch;
use crate::source::first_sight::Life;
use crate::source::{AgentEvent, TaggedSender, Transport, fd_probe};

use super::walk::{park_if_truncated_below_cursor, tail_life, walk_jsonl};
use super::{SourceDecoders, WatchCtx};

/// One healthy liveness-probe observation: which agent processes are verified
/// alive RIGHT NOW, and which OS pids hold each. The live-id set IS `pids_of`'s
/// key set, and `bind_pid`, its only writer, never leaves an id without a pid.
#[derive(Debug, Clone, Default)]
pub struct ProbeSnapshot {
    /// id → every live OS pid holding it: the exit watch ends a session only
    /// when the last of them dies. Many ids may share one pid — one codex
    /// process holds every rollout it has open.
    pids_of: HashMap<String, BTreeSet<i32>>,
    /// The ids whose CLI says that no turn of them runs.
    pub(crate) idle: HashSet<String>,
}

impl ProbeSnapshot {
    /// The ids this probe saw alive.
    #[cfg(test)]
    pub(crate) fn ids(&self) -> impl Iterator<Item = &String> {
        self.pids_of.keys()
    }
    /// `id`'s holders, ascending; empty when it is not alive.
    #[cfg(test)]
    pub(crate) fn pids(&self, id: &str) -> Vec<i32> {
        self.pids_of
            .get(id)
            .into_iter()
            .flatten()
            .copied()
            .collect()
    }
    /// Was `id` alive at probe time?
    pub(crate) fn contains(&self, id: &str) -> bool {
        self.pids_of.contains_key(id)
    }
    /// Did the probe see nothing alive? Distinct from a FAILED probe, which is `None`.
    #[cfg(any(test, feature = "harness"))]
    pub(crate) fn is_empty(&self) -> bool {
        self.pids_of.is_empty()
    }

    /// Record `pid` as one of `id`'s holders.
    pub fn bind_pid(&mut self, id: String, pid: i32) {
        self.pids_of.entry(id).or_default().insert(pid);
    }

    /// The holder a click on `id` focuses: its largest pid, so the choice never
    /// follows enumeration order (#252).
    pub(crate) fn focus_pid(&self, id: &str) -> Option<i32> {
        self.focus_pid_but(id, &[])
    }

    /// [`Self::focus_pid`] among the holders that are none of `shared`.
    pub(crate) fn focus_pid_but(&self, id: &str, shared: &[i32]) -> Option<i32> {
        let mut holders = self.pids_of.get(id)?.iter().rev();
        holders.find(|pid| !shared.contains(pid)).copied()
    }

    /// Build a snapshot from the regular files that live `comm_names`-named
    /// processes hold open under `root` — the skeleton the open-FD liveness
    /// sources share, under `LivenessProbe`'s explicit-failure contract: only a
    /// failed proc-table enumeration is `None`, the state that changes nothing
    /// (#223); an un-canonicalizable `root` (the source never ran) is `Some(empty)`.
    pub(crate) fn from_open_fds(
        root: &Path,
        comm_names: &[&str],
        recognize: impl Fn(&Path) -> bool,
        id_derive: super::IdDeriver,
    ) -> Option<Self> {
        Self::from_open_fds_with(
            root,
            comm_names,
            recognize,
            id_derive,
            fd_probe::pids_by_name,
            fd_probe::open_vnode_paths,
        )
    }

    /// [`from_open_fds`](Self::from_open_fds) with the two proc-table calls
    /// INJECTED, so the shell's own decisions — canonicalize-or-`Some(empty)`,
    /// enumeration-failure-is-`None` (#223), and the pid→path fan-out — are
    /// reachable from a test without any FFI.
    pub(crate) fn from_open_fds_with(
        root: &Path,
        comm_names: &[&str],
        recognize: impl Fn(&Path) -> bool,
        id_derive: super::IdDeriver,
        pids_by_name: impl Fn(&str) -> Option<Vec<i32>>,
        open_vnode_paths: impl Fn(i32) -> Vec<PathBuf>,
    ) -> Option<Self> {
        // Kernel-reported fd paths are fully resolved (/tmp → /private/tmp on
        // macOS), so an under-root compare against a raw root misses everything.
        let Ok(canonical) = root.canonicalize() else {
            debug!(
                root = ?root,
                "fd probe: root not canonicalizable; nothing alive there"
            );
            return Some(Self::default());
        };
        let mut pids = Vec::new();
        for name in comm_names {
            pids.extend(pids_by_name(name)?);
        }
        let pairs = pids.into_iter().flat_map(|pid| {
            open_vnode_paths(pid)
                .into_iter()
                .map(move |path| (pid, path))
        });
        Some(Self::from_open_fd_pairs(
            &canonical, pairs, recognize, id_derive,
        ))
    }

    /// The PURE join half of [`Self::from_open_fds`], drivable with synthetic
    /// `(pid, path)` pairs.
    pub(crate) fn from_open_fd_pairs(
        root: &Path,
        pairs: impl Iterator<Item = (i32, PathBuf)>,
        recognize: impl Fn(&Path) -> bool,
        id_derive: super::IdDeriver,
    ) -> Self {
        let mut snap = Self::default();
        for (pid, path) in pairs {
            if !path.starts_with(root) {
                continue;
            }
            if recognize(&path) {
                // Folded at the seam (`walk::id_path`), NOT in each source's
                // deriver — one id-space no new fd-probe source can forget.
                let id = (id_derive)(&super::walk::id_path(&path));
                debug!(
                    pid,
                    path = ?path,
                    session_id = ?id,
                    "fd probe: pid holds a transcript open"
                );
                snap.bind_pid(id, pid);
            }
        }
        snap
    }
}

/// Optional first-party liveness probe: the session ids — in the source's
/// `IdDeriver` id-space — of agent processes known to be ALIVE right now.
/// ADDITIVE-ONLY for admission: membership bypasses the first-sight gate's
/// recency half, never its ended-tail half. Failure is EXPLICIT: `None` means
/// the probe itself FAILED and callers must change NOTHING; `Some` with an
/// empty snapshot means it ran fine and nothing is alive — the distinction
/// `ProbeLadder`'s negative vouch (#223) rests on. `Arc<dyn Fn>` rather than a
/// fn pointer because the real probe captures its registry dir.
pub type LivenessProbe = Arc<dyn Fn() -> Option<ProbeSnapshot> + Send + Sync>;

/// Negative vouch (#223): a previously-vouched id must be MISSING from two
/// healthy probe snapshots at least this far apart before its exit is
/// confirmed, immune to Codex's brief drop-and-reopen fd gap on a write failure.
pub(super) const NEGATIVE_VOUCH_MIN_SPAN: Duration = Duration::from_secs(60);

/// Whether the liveness probe vouches for this transcript. A vouched-for file is
/// a RUNNING agent however old its mtime, so the first-sight gate must not hide
/// it. Subagent transcripts can never match — their stems are agent ids, not
/// session UUIDs.
pub(super) async fn probe_admits(
    path: &Path,
    decoders: SourceDecoders,
    ctx: &WatchCtx<'_>,
) -> bool {
    let live = ctx.live.lock().await;
    !live.is_empty() && live.contains(&decoders.id_derive.id_for(path))
}

/// The probe is ONGOING liveness, not just admission: emit a `ProofOfLife` per
/// vouched id after each refresh so the reducer can hold its sweep exemption
/// while the process lives; when the live signal disappears the emissions stop
/// and the exemption ages out.
pub(super) async fn emit_proof_of_life(
    live: &Arc<Mutex<HashSet<String>>>,
    idle: &HashSet<String>,
    source: &Arc<str>,
    tx: &TaggedSender,
) {
    // Snapshot before sending: holding the lock across `tx.send` would block
    // probe refreshes on a slow consumer for no reason.
    let vouches: Vec<AgentEvent> = live
        .lock()
        .await
        .iter()
        .map(|sid| AgentEvent::ProofOfLife {
            agent_id: AgentId::from_parts(source, sid),
            idle: idle.contains(sid),
        })
        .collect();
    for vouch in vouches {
        let _ = tx.send((Transport::Jsonl, vouch)).await;
    }
}

/// #223: the probe ladder's DERIVED liveness state. A session id the probe
/// previously vouched for that DISAPPEARS from a healthy snapshot is a
/// high-confidence exit — the registry entry was removed or hosts no session
/// now / the rollout fd closed, signals only the OWNING process can produce — so
/// the watcher can emit the `SessionEnd` the CLI never writes instead of waiting
/// out the reducer's stale sweep (`stale_threshold`). Confirmation needs the id
/// missing from two healthy observations at least `min_span` apart; a probe
/// FAILURE is never an observation.
///
/// A pure failure detector: [`fold`](ProbeLadder::fold) RETURNS the effects to
/// apply rather than emitting them, so it is unit-testable with synthetic time
/// and zero mocks.
pub(super) struct ProbeLadder {
    min_span: Duration,
    /// Ids vouched by an earlier healthy snapshot. An id stays "previously
    /// vouched" while its miss window runs, so the second observation can
    /// confirm it.
    prev_vouched: HashSet<String>,
    /// id → when a healthy snapshot FIRST came back without it. `Instant`
    /// (monotonic): a wall-clock jump must not fake a `min_span`.
    miss_since: HashMap<String, std::time::Instant>,
    /// pid → the session ids a healthy snapshot bound to it. An id a snapshot
    /// names is bound to exactly the pids it names it under; one it omits keeps
    /// its bindings and leaves via its last holder's `pid_died` or a confirmed
    /// exit, never by omission — the vouch ladder owns "gone" semantics.
    pid_bindings: HashMap<i32, HashSet<String>>,
}

/// What one [`ProbeLadder::fold`] decided the imperative shell must DO.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct ProbeOutcome {
    pub exits: Vec<String>,
    pub newly_watched: Vec<i32>,
}

impl ProbeLadder {
    pub(super) fn new(min_span: Duration) -> Self {
        Self {
            min_span,
            prev_vouched: HashSet::new(),
            miss_since: HashMap::new(),
            pid_bindings: HashMap::new(),
        }
    }

    /// Fold one HEALTHY snapshot: advance the negative-vouch miss windows and
    /// the pid bindings, returning the effects for the shell to emit + watch.
    /// Never called on a probe FAILURE — the shell forwards only `Some`
    /// snapshots.
    pub(super) fn fold(&mut self, snap: &ProbeSnapshot, now: std::time::Instant) -> ProbeOutcome {
        self.miss_since.retain(|id, _| !snap.contains(id));
        let missing: Vec<String> = self
            .prev_vouched
            .iter()
            .filter(|id| !snap.contains(id))
            .cloned()
            .collect();
        let mut exits = Vec::new();
        for id in missing {
            match self.miss_since.get(&id) {
                Some(first_miss) if now.duration_since(*first_miss) >= self.min_span => {
                    debug!(
                        session_id = ?id,
                        "negative vouch confirmed: probe stopped vouching; emitting SessionEnd"
                    );
                    self.forget(&id);
                    self.unbind(&id);
                    exits.push(id);
                }
                Some(_) => {}
                None => {
                    self.miss_since.insert(id, now);
                }
            }
        }
        // Ids whose miss window still runs must STAY vouched, or no later
        // snapshot can confirm them.
        self.prev_vouched = snap.pids_of.keys().cloned().collect();
        self.prev_vouched.extend(self.miss_since.keys().cloned());

        let mut newly_watched = Vec::new();
        for (id, pids) in &snap.pids_of {
            // A pid the snapshot no longer names under the id no longer holds
            // it up, so the pids it does name keep their instant exit.
            self.pid_bindings.retain(|pid, ids| {
                if !pids.contains(pid) {
                    ids.remove(id);
                }
                !ids.is_empty()
            });
            for pid in pids {
                let newly_seen = !self.pid_bindings.contains_key(pid);
                self.pid_bindings
                    .entry(*pid)
                    .or_default()
                    .insert(id.clone());
                if newly_seen {
                    newly_watched.push(*pid);
                }
            }
        }
        ProbeOutcome {
            exits,
            newly_watched,
        }
    }

    /// The instant-exit rung: the watched OS process `pid` died. Remove its
    /// whole binding and return the ids it held that no other pid still holds,
    /// `forget`ting each, so the slower negative-vouch rung can't re-confirm an
    /// exit this rung is about to emit.
    pub(super) fn pid_died(&mut self, pid: i32) -> Vec<String> {
        let held = self.pid_bindings.remove(&pid).unwrap_or_default();
        let ids: Vec<String> = held
            .into_iter()
            .filter(|id| !self.pid_bindings.values().any(|ids| ids.contains(id)))
            .collect();
        for id in &ids {
            self.forget(id);
        }
        ids
    }

    /// Disarm the negative-vouch ledger for `id` WITHOUT confirming anything —
    /// a later healthy snapshot must not open/age a miss window toward
    /// re-confirming an exit a faster rung already emitted. Every exit also drops
    /// the id's bindings: `unbind` on a confirmed one, the dead pid's own entry
    /// (the id's last) in `pid_died`.
    fn forget(&mut self, id: &str) {
        self.prev_vouched.remove(id);
        self.miss_since.remove(id);
    }

    /// Remove one session id from every pid's binding set, dropping pids whose
    /// set empties. The bindings inverse of `forget` — a confirmed exit needs
    /// both, because a codex-style process owns many rollouts and may outlive
    /// this session, so its eventual OS exit must not re-emit a SessionEnd for
    /// an already-confirmed id.
    fn unbind(&mut self, id: &str) {
        self.pid_bindings.retain(|_, ids| {
            ids.remove(id);
            !ids.is_empty()
        });
    }
}

/// ONE exit path for every watcher-synthesized session end, shared by the
/// negative-vouch and instant-exit arms so the two can't fork. Drain FIRST,
/// then un-claim (which lets a LATER append re-register via `walk_jsonl`):
/// an instant exit can beat a pre-death write's notify, and un-claiming with
/// bytes pending re-enters that chunk as a first-sight — a ghost, every rung disarmed.
pub(super) async fn emit_session_exit(id: &str, decoders: SourceDecoders, ctx: &WatchCtx<'_>) {
    let claimed: Vec<PathBuf> = {
        let seen = ctx.seen.lock().await;
        seen.keys()
            .filter(|p| decoders.id_derive.id_for(p) == id)
            .cloned()
            .collect()
    };
    for path in &claimed {
        // A truncated-below-cursor file must be parked at its new EOF, not
        // handed to the walk's truncation arm (cursor→0, whole-file replay).
        park_if_truncated_below_cursor(path, ctx).await;
        walk_jsonl(path, decoders, ctx, false).await;
    }
    let agent_id = AgentId::from_parts(ctx.source, id);
    let _ = ctx
        .tx
        .send((
            Transport::Jsonl,
            AgentEvent::SessionEnd {
                agent_id,
                as_child: false,
            },
        ))
        .await;
    {
        let mut seen = ctx.seen.lock().await;
        for path in &claimed {
            seen.remove(path);
        }
    }
    // Purge `live` too: only a HEALTHY refresh rewrites it, so a probe FAILURE
    // would keep vouching this id and replay it into a phantom SessionStart.
    ctx.live.lock().await.remove(id);
}

/// The imperative SHELL over [`ProbeLadder::fold`]: returns a healthy snapshot's idle
/// ids, so the caller re-emits `ProofOfLife` only when one landed. On a probe FAILURE (`None`) or no probe wired:
/// change NOTHING — `ctx.live` keeps the previous ids, the miss windows neither
/// advance nor confirm, no bindings move (the reducer's TTL absorbs the gap).
pub(super) async fn refresh_probe_snapshot(
    probe: Option<&LivenessProbe>,
    ladder: &mut ProbeLadder,
    exit_watch: Option<&ExitWatch>,
    decoders: SourceDecoders,
    ctx: &WatchCtx<'_>,
) -> Option<HashSet<String>> {
    let probe = probe?;
    // `spawn_blocking`, not `block_in_place`: the probe is blocking std::fs and
    // libproc, and `block_in_place` panics on a current-thread runtime.
    let probe = Arc::clone(probe);
    let snap = match tokio::task::spawn_blocking(move || probe()).await {
        Ok(Some(snap)) => snap,
        Ok(None) => {
            debug!(
                "liveness probe failed; keeping the previous snapshot (failure changes nothing)"
            );
            return None;
        }
        Err(join_err) => {
            tracing::warn!(error = %join_err, "liveness probe task panicked; keeping the previous snapshot");
            return None;
        }
    };
    *ctx.live.lock().await = snap.pids_of.keys().cloned().collect();
    let outcome = ladder.fold(&snap, std::time::Instant::now());
    for id in &outcome.exits {
        emit_session_exit(id, decoders, ctx).await;
    }
    for pid in outcome.newly_watched {
        if let Some(watch) = exit_watch {
            // A pid whose kernel registration fails (EPERM) is not retried — the
            // slower rungs cover.
            watch.watch(pid);
        }
    }
    Some(snap.idle)
}

/// Re-ask the probe, on each SCAN pass, about every known-but-never-registered
/// file, resetting a vouched one's cursor to 0: the probe is consulted only in
/// `walk_jsonl`'s !known first-sight branch, so a TRANSIENT miss (registry file
/// mid-rewrite, a read race) would gate a live session PERMANENTLY — every later
/// pass exits at `cursor == file_len` and never asks again.
pub(super) async fn revouch_gated_files(decoders: SourceDecoders, ctx: &WatchCtx<'_>) {
    // Empty = no probe wired, or nothing live: a probe-less source then pays one
    // lock check per pass, not a metadata read per gated file.
    if ctx.live.lock().await.is_empty() {
        return;
    }
    let candidates: Vec<(PathBuf, u64)> = {
        let cursors = ctx.cursors.lock().await;
        cursors.iter().map(|(p, c)| (p.clone(), *c)).collect()
    };
    for (path, cursor) in candidates {
        // ANY entry skips: registered ones leave the candidate set (so this cannot
        // loop), and replaying an ENDED, still-vouched one bursts stale activity.
        if ctx.seen.lock().await.contains_key(&path) {
            continue;
        }
        // Only a file parked exactly at EOF is stuck; a pending append revives it.
        let meta = match tokio::fs::metadata(&path).await {
            Ok(m) => m,
            Err(e) => {
                if e.kind() == std::io::ErrorKind::NotFound {
                    // Prune, or a lost notify Remove leaves a forever-candidate.
                    ctx.cursors.lock().await.remove(&path);
                }
                continue;
            }
        };
        if meta.len() != cursor {
            continue;
        }
        if !probe_admits(&path, decoders, ctx).await {
            continue;
        }
        // Last, so the bounded tail read costs only the vouched candidates. An
        // ENDED one is refused here — resetting undoes the terminator gate — and
        // stays unseen, not `Sight::Ended`: an ended mark would keep a resume
        // whose first append shows no life from ever registering.
        if tail_life(&path, ctx.source, decoders).await == Some(Life::Ended) {
            continue;
        }
        ctx.cursors.lock().await.insert(path, 0);
    }
}
